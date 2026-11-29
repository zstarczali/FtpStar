//! Compressed archives (.zip, .7z, .tar, .tar.gz / .tgz) in the local panes:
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

fn open_tar(path: &Path, k: Kind) -> Result<tar::Archive<Box<dyn Read>>, String> {
    let f = BufReader::new(File::open(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let r: Box<dyn Read> = if k == Kind::TarGz { Box::new(flate2::read::GzDecoder::new(f)) } else { Box::new(f) };
    Ok(tar::Archive::new(r))
}

fn build_index(path: &Path) -> Result<BTreeMap<String, Item>, String> {
    let k = kind(&path.to_string_lossy()).ok_or("not an archive")?;
    let mut m = BTreeMap::new();
    let mut add = |name: &str, dir: bool, size: u64, mtime: Option<i64>| {
        let Some(n) = clean(name) else { return };
        // the folders above it
        let mut p = n.as_str();
        while let Some((parent, _)) = p.rsplit_once('/') {
            m.entry(parent.to_string()).or_insert(Item { dir: true, size: 0, mtime: None });
            p = parent;
        }
        m.insert(n, Item { dir, size: if dir { 0 } else { size }, mtime });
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

fn set_mtime(p: &Path, mtime: Option<i64>) {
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
    if k == Kind::SevenZ {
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
    let stem = [".tar.gz", ".tgz", ".tar", ".zip", ".jar", ".7z"].iter().find(|e| l.ends_with(*e)).map(|e| &n[..n.len() - e.len()]).unwrap_or(&n);
    arch.with_file_name(if stem.is_empty() { "archive" } else { stem })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn zip_and_tar() {
        let dir = std::env::temp_dir().join(format!("ftpstar-arch-test-{}", std::process::id()));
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
}
