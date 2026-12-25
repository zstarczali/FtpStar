//! Compressed archives (.zip, .7z, .tar, .tar.gz / .tgz, .lha / .lzh) and
//! CD and disk images (.iso, .img) in the local panes:
//! opened like a folder ("/a/b.zip/docs/readme.txt"), read-only. Files are
//! copied out of them by extracting, and "Extract" unpacks the whole package.

use crate::conn::WalkItem;
use crate::xfer::{sort_entries, Entry};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Zip,
    Tar,
    TarGz,
    SevenZ,
    Lha,
    Image,
}

fn kind(name: &str) -> Option<Kind> {
    let n = name.to_lowercase();
    if n.ends_with(".zip") || n.ends_with(".jar") {
        Some(Kind::Zip)
    } else if n.ends_with(".tar.gz") || n.ends_with(".tgz") {
        Some(Kind::TarGz)
    } else if n.ends_with(".tar") {
        Some(Kind::Tar)
    } else if n.ends_with(".7z") {
        Some(Kind::SevenZ)
    } else if n.ends_with(".lha") || n.ends_with(".lzh") {
        Some(Kind::Lha)
    } else if n.ends_with(".iso") || n.ends_with(".img") {
        Some(Kind::Image)
    } else {
        None
    }
}

pub fn read_only() -> String {
    crate::settings::tr("A tömörített fájl tartalma csak olvasható. Csomagold ki, ha módosítani szeretnéd.", "The contents of an archive are read-only. Extract it to make changes.")
}

/// A local path that is an archive or in one: (the archive file, the path in it, "" for its root).
pub fn split(path: &str) -> Option<(PathBuf, String)> {
    let comps: Vec<_> = Path::new(path).components().collect();
    let mut acc = PathBuf::new();
    for (i, c) in comps.iter().enumerate() {
        acc.push(c);
        if kind(&acc.to_string_lossy()).is_some() && acc.is_file() {
            let rest: Vec<String> = comps[i + 1..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            return Some((acc, rest.join("/")));
        }
    }
    None
}

/// The path is inside an archive (or is one, opened as a folder).
pub fn inside(path: &str) -> bool {
    split(path).is_some()
}

#[derive(Clone)]
struct Item {
    dir: bool,
    size: u64,
    mtime: Option<i64>,
    /// Where it is on a CD.
    pieces: Vec<(u64, u64)>,
}

/// Every file and folder of an archive by its "a/b" path (folders made up
/// for the paths that only appear in file names).
type Index = Arc<BTreeMap<String, Item>>;

/// A clean "a/b" path of an archive member, or None for one that would leave the target folder.
fn clean(name: &str) -> Option<String> {
    let mut parts = vec![];
    for c in Path::new(&name.replace('\\', "/")).components() {
        match c {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() { None } else { Some(parts.join("/")) }
}

fn zip_time(t: Option<zip::DateTime>) -> Option<i64> {
    let t = t?;
    let d = chrono::NaiveDate::from_ymd_opt(t.year() as i32, t.month() as u32, t.day() as u32)?;
    Some(d.and_hms_opt(t.hour() as u32, t.minute() as u32, t.second() as u32)?.and_utc().timestamp())
}

fn nt_time(e: &sevenz_rust2::ArchiveEntry) -> Option<i64> {
    if !e.has_last_modified_date {
        return None;
    }
    std::time::SystemTime::from(e.last_modified_date()).duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

fn seven_err(path: &Path, e: sevenz_rust2::Error) -> String {
    let s = e.to_string();
    if s.to_lowercase().contains("password") {
        return crate::settings::tr(&format!("{}: jelszóval védett 7z, ezt nem tudom megnyitni.", path.display()), &format!("{}: password-protected 7z, it cannot be opened.", path.display()));
    }
    format!("{}: {s}", path.display())
}

type Lha = delharc::LhaDecodeReader<BufReader<File>>;

fn lha_err(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

/// At its first member.
fn open_lha(path: &Path) -> Result<Lha, String> {
    let f = BufReader::new(File::open(path).map_err(|e| lha_err(path, e))?);
    delharc::LhaDecodeReader::new(f).map_err(|e| lha_err(path, e))
}

/// The "a/b" path of a member and whether it is a folder; None for a link or a member without a name.
/// Most of these archives are from the Amiga: Latin-1 names, with characters
/// Windows cannot have ("{3f}", as in the Amiga disk images).
fn lha_name(h: &delharc::LhaHeader) -> Option<(String, bool)> {
    if h.parse_unix_permissions().is_some_and(|p| p.is_link()) {
        return None;
    }
    let (mut path, mut file) = (vec![], vec![]);
    for x in h.iter_extra() {
        match x {
            [1, d @ ..] => file = d.to_vec(),
            [2, d @ ..] => path = d.to_vec(),
            _ => {}
        }
    }
    if file.is_empty() {
        file = h.filename.to_vec();
    }
    // the Amiga puts the file comment after the name
    file.truncate(file.iter().position(|b| *b == 0).unwrap_or(file.len()));
    path.push(b'/');
    path.extend(file);
    let sep = |b: &u8| matches!(*b, b'/' | b'\\' | 0xff);
    let dir = h.is_directory() || path.last().is_some_and(sep);
    let mut out = vec![];
    for p in path.split(sep).filter(|p| !p.is_empty() && *p != b".") {
        if p == b".." {
            return None;
        }
        out.push(match std::str::from_utf8(p) {
            Ok(s) if !s.is_ascii() => s.chars().map(|c| if c.is_control() || ":*?\"<>|".contains(c) { '_' } else { c }).collect(),
            _ => crate::adf::host_name(p),
        });
    }
    if out.is_empty() { None } else { Some((out.join("/"), dir)) }
}

fn lha_time(h: &delharc::LhaHeader) -> Option<i64> {
    h.parse_last_modified().to_local().map(|t| t.timestamp())
}

fn open_tar(path: &Path, k: Kind) -> Result<tar::Archive<Box<dyn Read>>, String> {
    let f = BufReader::new(File::open(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let r: Box<dyn Read> = if k == Kind::TarGz { Box::new(flate2::read::GzDecoder::new(f)) } else { Box::new(f) };
    Ok(tar::Archive::new(r))
}

fn build_index(path: &Path) -> Result<BTreeMap<String, Item>, String> {
    let k = kind(&path.to_string_lossy()).ok_or("not an archive")?;
    let mut m = BTreeMap::new();
    if k == Kind::Image {
        crate::image::Image::open(path)?.members(&mut |e| {
            m.insert(e.name, Item { dir: e.dir, size: e.size, mtime: e.mtime, pieces: e.pieces });
        })?;
        return Ok(m);
    }
    let mut add = |name: &str, dir: bool, size: u64, mtime: Option<i64>| {
        let Some(n) = clean(name) else { return };
        // the folders above it
        let mut p = n.as_str();
        while let Some((parent, _)) = p.rsplit_once('/') {
            m.entry(parent.to_string()).or_insert(Item { dir: true, size: 0, mtime: None, pieces: vec![] });
            p = parent;
        }
        m.insert(n, Item { dir, size: if dir { 0 } else { size }, mtime, pieces: vec![] });
    };
    if k == Kind::SevenZ {
        let a = sevenz_rust2::Archive::open(path).map_err(|e| seven_err(path, e))?;
        for e in &a.files {
            if e.is_anti_item {
                continue;
            }
            add(e.name(), e.is_directory(), e.size(), nt_time(e));
        }
    } else if k == Kind::Zip {
        let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut z = zip::ZipArchive::new(BufReader::new(f)).map_err(|e| format!("{}: {e}", path.display()))?;
        for i in 0..z.len() {
            let e = z.by_index_raw(i).map_err(|e| e.to_string())?;
            add(e.name(), e.is_dir(), e.size(), zip_time(e.last_modified()));
        }
    } else if k == Kind::Lha {
        let mut r = open_lha(path)?;
        let mut any = false;
        loop {
            if let Some((name, dir)) = lha_name(r.header()) {
                add(&name, dir, r.header().original_size, lha_time(r.header()));
                any = true;
            }
            match r.seek_next_file() {
                Ok(true) => {}
                Ok(false) => break,
                // cut off, or something after the end: what is before it can be used
                Err(_) if any => break,
                Err(e) => return Err(lha_err(path, e)),
            }
        }
    } else {
        let mut a = open_tar(path, k)?;
        for e in a.entries().map_err(|e| format!("{}: {e}", path.display()))? {
            let e = e.map_err(|e| format!("{}: {e}", path.display()))?;
            let h = e.header();
            let t = h.entry_type();
            if !(t.is_file() || t.is_dir()) {
                continue;
            }
            let name = e.path().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
            add(&name, t.is_dir(), h.size().unwrap_or(0), h.mtime().ok().map(|x| x as i64));
        }
    }
    Ok(m)
}

/// The index of an archive, kept while the file stays the same.
fn index(path: &Path) -> Result<Index, String> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u64, Option<std::time::SystemTime>, Index)>>> = OnceLock::new();
    let md = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let stamp = (md.len(), md.modified().ok());
    let cache = CACHE.get_or_init(Default::default);
    if let Some((l, t, ix)) = cache.lock().unwrap().get(path) {
        if (*l, *t) == stamp {
            return Ok(ix.clone());
        }
    }
    let ix: Index = Arc::new(build_index(path)?);
    let mut c = cache.lock().unwrap();
    if c.len() > 16 {
        c.clear();
    }
    c.insert(path.to_path_buf(), (stamp.0, stamp.1, ix.clone()));
    Ok(ix)
}

fn children<'a>(ix: &'a BTreeMap<String, Item>, dir: &'a str) -> impl Iterator<Item = (&'a str, &'a Item)> + 'a {
    ix.iter().filter_map(move |(k, v)| {
        let rest = if dir.is_empty() { k.as_str() } else { k.strip_prefix(dir)?.strip_prefix('/')? };
        (!rest.is_empty() && !rest.contains('/')).then_some((rest, v))
    })
}

/// The folder `inner` of the archive.
pub fn list(arch: &Path, inner: &str) -> Result<Vec<Entry>, String> {
    let ix = index(arch)?;
    if !inner.is_empty() && !ix.get(inner).is_some_and(|i| i.dir) {
        return Err(format!("{inner}: not found"));
    }
    let mut v: Vec<Entry> = children(&ix, inner)
        .map(|(name, i)| Entry { name: name.to_string(), dir: i.dir, size: i.size, mtime: i.mtime, perms: None, link: false })
        .collect();
    sort_entries(&mut v);
    Ok(v)
}

/// (exists, dir, size, mtime)
pub fn stat(arch: &Path, inner: &str) -> (bool, bool, u64, Option<i64>) {
    if inner.is_empty() {
        return (true, true, 0, None);
    }
    match index(arch).ok().and_then(|ix| ix.get(inner).cloned()) {
        Some(i) => (true, i.dir, i.size, i.mtime),
        None => (false, false, 0, None),
    }
}

/// Everything under a folder of the archive ("a/b.txt" relative to it).
pub fn walk(arch: &Path, inner: &str) -> Result<Vec<WalkItem>, String> {
    let ix = index(arch)?;
    let pre = if inner.is_empty() { String::new() } else { format!("{inner}/") };
    Ok(ix
        .iter()
        .filter_map(|(k, i)| k.strip_prefix(&pre).map(|rel| WalkItem { rel: rel.to_string(), dir: i.dir, size: i.size, mtime: i.mtime }))
        .collect())
}

pub(crate) fn set_mtime(p: &Path, mtime: Option<i64>) {
    if let Some(t) = mtime.filter(|t| *t > 0) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(p) {
            let _ = f.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(t as u64));
        }
    }
}

/// Extracts `inner` (a file, a folder, or "" for everything) to `to`:
/// a file becomes the file `to`, a folder's contents go into the folder `to`.
pub fn extract(arch: &Path, inner: &str, to: &Path) -> Result<(), String> {
    let k = kind(&arch.to_string_lossy()).ok_or("not an archive")?;
    let ix = index(arch)?;
    let whole_dir = inner.is_empty() || ix.get(inner).is_some_and(|i| i.dir);
    if !whole_dir && !ix.contains_key(inner) {
        return Err(format!("{inner}: not found"));
    }
    // where a member goes, or None when it is not wanted
    let target = |name: &str| -> Option<PathBuf> {
        let n = clean(name)?;
        if !whole_dir {
            return (n == inner).then(|| to.to_path_buf());
        }
        let rel = if inner.is_empty() { n.as_str() } else { n.strip_prefix(inner)?.strip_prefix('/')? };
        Some(rel.split('/').fold(to.to_path_buf(), |p, s| p.join(s)))
    };
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    if whole_dir {
        std::fs::create_dir_all(to).map_err(|e| err(to, e))?;
    }
    let write = |dst: &Path, r: &mut dyn Read, mtime: Option<i64>| -> Result<(), String> {
        if let Some(d) = dst.parent() {
            std::fs::create_dir_all(d).map_err(|e| err(d, e))?;
        }
        let mut f = File::create(dst).map_err(|e| err(dst, e))?;
        std::io::copy(r, &mut f).map_err(|e| err(dst, e))?;
        drop(f);
        set_mtime(dst, mtime);
        Ok(())
    };
    if k == Kind::Image {
        let mut img = crate::image::Image::open(arch)?;
        for (name, i) in ix.iter() {
            let Some(dst) = target(name) else { continue };
            if i.dir {
                std::fs::create_dir_all(&dst).map_err(|e| err(&dst, e))?;
            } else {
                img.read(name, i.size, &i.pieces, &mut |r| write(&dst, r, i.mtime))?;
            }
        }
    } else if k == Kind::SevenZ {
        let mut r = sevenz_rust2::ArchiveReader::open(arch, sevenz_rust2::Password::empty()).map_err(|e| seven_err(arch, e))?;
        let mut fail = None;
        r.for_each_entries(|e, rd| {
            let Some(dst) = target(e.name()) else { return Ok(true) };
            let res = if e.is_directory() {
                std::fs::create_dir_all(&dst).map_err(|er| err(&dst, er))
            } else if e.is_anti_item {
                Ok(())
            } else {
                write(&dst, rd, nt_time(e))
            };
            match res {
                Ok(()) => Ok(true),
                Err(m) => {
                    fail = Some(m);
                    Err(std::io::Error::other("stopped").into())
                }
            }
        })
        .or_else(|e| match fail.take() {
            Some(m) => Err(m),
            None => Err(seven_err(arch, e)),
        })?;
        if let Some(m) = fail {
            return Err(m);
        }
    } else if k == Kind::Zip {
        let f = File::open(arch).map_err(|e| err(arch, e))?;
        let mut z = zip::ZipArchive::new(BufReader::new(f)).map_err(|e| format!("{}: {e}", arch.display()))?;
        for i in 0..z.len() {
            let mut e = z.by_index(i).map_err(|e| format!("{}: {e}", arch.display()))?;
            let Some(dst) = target(e.name()) else { continue };
            if e.is_dir() {
                std::fs::create_dir_all(&dst).map_err(|e| err(&dst, e))?;
            } else {
                let mtime = zip_time(e.last_modified());
                write(&dst, &mut e, mtime)?;
            }
        }
    } else if k == Kind::Lha {
        let mut r = open_lha(arch)?;
        loop {
            if let Some((name, dir)) = lha_name(r.header()) {
                if let Some(dst) = target(&name) {
                    if dir {
                        std::fs::create_dir_all(&dst).map_err(|e| err(&dst, e))?;
                    } else {
                        if !r.is_decoder_supported() {
                            let m = String::from_utf8_lossy(&r.header().compression).into_owned();
                            return Err(crate::settings::tr(&format!("{name}: ismeretlen LHA tömörítés ({m})"), &format!("{name}: unknown LHA compression ({m})")));
                        }
                        let mtime = lha_time(r.header());
                        write(&dst, &mut r, mtime)?;
                        if !r.crc_is_ok() {
                            let _ = std::fs::remove_file(&dst);
                            return Err(crate::settings::tr(&format!("{name}: sérült a tömörített fájlban (hibás CRC)"), &format!("{name}: damaged in the archive (wrong CRC)")));
                        }
                    }
                    if !whole_dir {
                        break;
                    }
                }
            }
            if !r.seek_next_file().map_err(|e| lha_err(arch, e))? {
                break;
            }
        }
    } else {
        let mut a = open_tar(arch, k)?;
        for e in a.entries().map_err(|e| err(arch, e))? {
            let mut e = e.map_err(|e| err(arch, e))?;
            let t = e.header().entry_type();
            if !(t.is_file() || t.is_dir()) {
                continue;
            }
            let name = e.path().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
            let Some(dst) = target(&name) else { continue };
            if t.is_dir() {
                std::fs::create_dir_all(&dst).map_err(|e| err(&dst, e))?;
            } else {
                let mtime = e.header().mtime().ok().map(|x| x as i64);
                write(&dst, &mut e, mtime)?;
            }
        }
    }
    Ok(())
}

/// A file of an archive copied to a fresh temporary folder (to open it, or to upload it).
pub fn extract_temp(path: &str) -> Result<String, String> {
    let (arch, inner) = split(path).ok_or("not in an archive")?;
    let name = inner.rsplit('/').next().unwrap_or("file").to_string();
    let out = PathBuf::from(crate::commands::temp_dir()?).join(name);
    extract(&arch, &inner, &out)?;
    Ok(out.display().to_string())
}

/// The folder an archive is unpacked into: its name without the extension.
pub fn default_folder(arch: &Path) -> PathBuf {
    let n = arch.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let l = n.to_lowercase();
    let stem = [".tar.gz", ".tgz", ".tar", ".zip", ".jar", ".7z", ".lha", ".lzh", ".iso", ".img"].iter().find(|e| l.ends_with(*e)).map(|e| &n[..n.len() - e.len()]).unwrap_or(&n);
    arch.with_file_name(if stem.is_empty() { "archive" } else { stem })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn zip_and_tar() {
        let dir = std::env::temp_dir().join(format!("filestar-arch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // zip
        let zp = dir.join("t.zip");
        let mut z = zip::ZipWriter::new(File::create(&zp).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("a/b.txt", o).unwrap();
        z.write_all(b"hello").unwrap();
        z.start_file("c.txt", o).unwrap();
        z.write_all(b"x").unwrap();
        z.start_file("../evil.txt", o).unwrap();
        z.write_all(b"no").unwrap();
        z.finish().unwrap();
        let (arch, inner) = split(&dir.join("t.zip").join("a").display().to_string()).unwrap();
        assert_eq!(inner, "a");
        let names: Vec<_> = list(&arch, "").unwrap().into_iter().map(|e| (e.name, e.dir)).collect();
        assert_eq!(names, vec![("a".to_string(), true), ("c.txt".to_string(), false)]);
        assert_eq!(list(&arch, "a").unwrap()[0].size, 5);
        let out = dir.join("out");
        extract(&arch, "", &out).unwrap();
        assert_eq!(std::fs::read(out.join("a/b.txt")).unwrap(), b"hello");
        assert!(!dir.join("evil.txt").exists());
        extract(&arch, "a/b.txt", &dir.join("one.txt")).unwrap();
        assert_eq!(std::fs::read(dir.join("one.txt")).unwrap(), b"hello");
        assert_eq!(default_folder(&arch), dir.join("t"));
        // tar.gz
        let tp = dir.join("t.tar.gz");
        let gz = flate2::write::GzEncoder::new(File::create(&tp).unwrap(), flate2::Compression::default());
        let mut tb = tar::Builder::new(gz);
        let mut h = tar::Header::new_gnu();
        h.set_size(3);
        h.set_mode(0o644);
        h.set_cksum();
        tb.append_data(&mut h, "d/e.txt", &b"abc"[..]).unwrap();
        tb.into_inner().unwrap().finish().unwrap();
        assert_eq!(walk(&tp, "").unwrap().len(), 2);
        extract(&tp, "d", &dir.join("d2")).unwrap();
        assert_eq!(std::fs::read(dir.join("d2/e.txt")).unwrap(), b"abc");
        // 7z
        let sp = dir.join("t.7z");
        sevenz_rust2::compress_to_path(dir.join("out"), &sp).unwrap();
        let all = walk(&sp, "").unwrap();
        assert!(all.iter().any(|w| w.rel.ends_with("a/b.txt") && w.size == 5), "{:?}", all.iter().map(|w| &w.rel).collect::<Vec<_>>());
        extract(&sp, "", &dir.join("s")).unwrap();
        let got: Vec<_> = walk(&sp, "").unwrap().into_iter().filter(|w| w.rel.ends_with("b.txt")).collect();
        assert_eq!(std::fs::read(dir.join("s").join(&got[0].rel)).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn crc16(b: &[u8]) -> u16 {
        b.iter().fold(0u16, |c, b| (0..8).fold(c ^ *b as u16, |c, _| if c & 1 == 1 { c >> 1 ^ 0xA001 } else { c >> 1 }))
    }

    /// A stored member with a level 0 header, as the Amiga's LhA writes it.
    fn member(name: &[u8], method: &[u8], data: &[u8]) -> Vec<u8> {
        let mut h = method.to_vec();
        h.extend((data.len() as u32).to_le_bytes());
        h.extend((data.len() as u32).to_le_bytes());
        h.extend([0x00, 0x60, 0x21, 0x28, 0x20, 0, name.len() as u8]); // 2000-01-01 12:00
        h.extend(name);
        h.extend(crc16(data).to_le_bytes());
        let mut out = vec![h.len() as u8, h.iter().fold(0u8, |s, b| s.wrapping_add(*b))];
        out.extend(h);
        out.extend(data);
        out
    }

    #[test]
    fn lha() {
        use chrono::TimeZone;
        let dir = std::env::temp_dir().join(format!("filestar-lha-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.LHA");
        let all = [
            member(b"Game/ReadMe\0a comment", b"-lh0-", b"hello"),
            member(b"Game/what?.\xe9", b"-lh0-", b"x"),
            member(b"Empty\\", b"-lhd-", b""),
            member(b"../evil", b"-lh0-", b"no"),
            member(b"new", b"-lh9-", b"abc"),
        ]
        .concat();
        let mut b = all.clone();
        b.push(0);
        std::fs::write(&p, &b).unwrap();
        assert!(inside(&p.join("Game").display().to_string()));
        assert_eq!(default_folder(&p), dir.join("t"));
        let names: Vec<_> = walk(&p, "").unwrap().into_iter().map(|w| (w.rel, w.dir, w.size)).collect();
        let want = [("Empty", true, 0), ("Game", true, 0), ("Game/ReadMe", false, 5), ("Game/what{3f}.\u{e9}", false, 1), ("new", false, 3)];
        assert_eq!(names, want.map(|(n, d, s)| (n.to_string(), d, s)));
        let noon = chrono::Local.with_ymd_and_hms(2000, 1, 1, 12, 0, 0).unwrap().timestamp();
        assert_eq!(stat(&p, "Game/ReadMe"), (true, false, 5, Some(noon)));
        extract(&p, "Game", &dir.join("g")).unwrap();
        assert_eq!(std::fs::read(dir.join("g/ReadMe")).unwrap(), b"hello");
        assert_eq!(std::fs::read(dir.join("g/what{3f}.\u{e9}")).unwrap(), b"x");
        assert!(extract(&p, "new", &dir.join("new")).unwrap_err().contains("-lh9-"));
        // a damaged file is reported and not left there; a cut off archive shows what it has
        let at = all.windows(5).position(|w| w == b"hello").unwrap();
        b[at] ^= 1;
        b.truncate(all.len() - 20);
        std::fs::write(&p, &b).unwrap();
        assert!(list(&p, "Game").unwrap().len() == 2);
        assert!(extract(&p, "Game/ReadMe", &dir.join("bad")).unwrap_err().contains("CRC"));
        assert!(!dir.join("bad").exists());
        assert!(extract(&p, "", &dir.join("cut")).is_err());
        std::fs::write(&p, b"not an archive at all, just some text").unwrap();
        assert!(list(&p, "").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
