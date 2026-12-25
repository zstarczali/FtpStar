//! What is in an .iso or .img file, for `archive`: it opens like a .zip,
//! read-only. Recognised by the contents: a CD (ISO 9660 with Rock Ridge or
//! Joliet names, also with raw 2352-byte sectors), an Amiga floppy or hard
//! disk, or FAT12 / 16 / 32 (through the fatfs crate), with a partition table or without.

use crate::hdf::Hdf;
use crate::settings::tr;
use crate::vhd::Img;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// A file or folder of an image.
pub struct Member {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub mtime: Option<i64>,
    /// A CD: (first sector, bytes) of its pieces.
    pub pieces: Vec<(u64, u64)>,
}

type Fat = fatfs::FileSystem<Part>;

enum Kind {
    Iso(Cd),
    Adf(PathBuf),
    Hdf(Hdf),
    /// (its folder, "" when it is the only one)
    Fat(Vec<(String, Fat)>),
}

pub struct Image(Kind);

fn bad(e: impl std::fmt::Display) -> String {
    tr(&format!("Hiba a képfájlban: {e}"), &format!("Error in the image: {e}"))
}

/// A name the host can have; None for "", "." and "..".
fn safe(name: &str) -> Option<String> {
    let s: String = name.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    if s.is_empty() || s == "." || s == ".." { None } else { Some(s) }
}

impl Image {
    pub fn open(path: &Path) -> Result<Self, String> {
        let err = |e: io::Error| format!("{}: {e}", path.display());
        let mut img = Img::open(File::open(path).map_err(err)?)?;
        let size = img.size();
        if let Some(cd) = Cd::open(&mut img)? {
            return Ok(Self(Kind::Iso(cd)));
        }
        let mut head = [0u8; 512];
        img.seek(SeekFrom::Start(0)).and_then(|_| img.read_exact(&mut head)).map_err(err)?;
        if &head[..3] == b"DOS" && matches!(size, 901_120 | 1_802_240) {
            return Ok(Self(Kind::Adf(path.to_path_buf())));
        }
        if let Ok(h) = Hdf::open(path, false) {
            return Ok(Self(Kind::Hdf(h)));
        }
        if let Some(v) = fat(&img, &head)? {
            return Ok(Self(Kind::Fat(v)));
        }
        let mut b = [0u8; 6];
        let udf = (16..32).any(|s| img.seek(SeekFrom::Start(s * 2048)).and_then(|_| img.read_exact(&mut b)).is_ok() && &b[1..4] == b"NSR" || &b[1..6] == b"BEA01");
        Err(if udf {
            tr("Ez egy UDF lemez (DVD / Blu-ray) ISO 9660 rész nélkül, ezt a FileStar nem ismeri.", "This is a UDF disc (DVD / Blu-ray) without an ISO 9660 part, FileStar does not know it.")
        } else {
            tr("Ismeretlen fájlrendszer a képfájlban. FAT, ISO 9660 és Amiga lemezek képe nyitható meg.", "Unknown file system in the image. Images of FAT, ISO 9660 and Amiga disks can be opened.")
        })
    }

    pub fn members(&mut self, add: &mut dyn FnMut(Member)) -> Result<(), String> {
        let mut walked = |v: Vec<crate::conn::WalkItem>| v.into_iter().for_each(|w| add(Member { name: w.rel, dir: w.dir, size: w.size, mtime: w.mtime, pieces: vec![] }));
        match &mut self.0 {
            Kind::Iso(cd) => cd.members(add),
            Kind::Adf(p) => crate::adf::local_read(p, |v| v.walk("")).map(walked),
            Kind::Hdf(h) => {
                // a partition with an unknown file system does not hide the others
                let top = h.list("")?;
                let mut fail = None;
                match h.walk("") {
                    Ok(v) => walked(v),
                    Err(e) => {
                        let mut any = false;
                        for t in top {
                            if let Ok(v) = h.walk(&t.name) {
                                any = true;
                                walked(v.into_iter().map(|w| crate::conn::WalkItem { rel: format!("{}/{}", t.name, w.rel), ..w }).collect());
                            }
                        }
                        if !any {
                            fail = Some(e);
                        }
                    }
                }
                fail.map_or(Ok(()), Err)
            }
            Kind::Fat(v) => {
                for (folder, fs) in v {
                    if !folder.is_empty() {
                        add(Member { name: folder.clone(), dir: true, size: 0, mtime: None, pieces: vec![] });
                    }
                    fat_walk(fs.root_dir(), folder, 0, add).map_err(bad)?;
                }
                Ok(())
            }
        }
    }

    /// Hands a reader of a file to `f`.
    pub fn read(&mut self, name: &str, size: u64, pieces: &[(u64, u64)], f: &mut dyn FnMut(&mut dyn Read) -> Result<(), String>) -> Result<(), String> {
        let mut whole = |r: &mut dyn Read| {
            let mut n = Count(r, 0);
            f(&mut n)?;
            if n.1 == size { Ok(()) } else { Err(bad(format!("{name}: {} / {size}", n.1))) }
        };
        match &mut self.0 {
            Kind::Iso(cd) => whole(&mut CdFile { cd, pieces: pieces.to_vec(), at: 0 }),
            Kind::Adf(p) => whole(&mut Cursor::new(crate::adf::local_read(p, |v| v.read_file(name))?)),
            Kind::Hdf(h) => whole(&mut Cursor::new(h.read_file(name)?.0)),
            Kind::Fat(v) => {
                for (folder, fs) in v {
                    let rest = if folder.is_empty() { Some(name) } else { name.strip_prefix(folder.as_str()).and_then(|r| r.strip_prefix('/')) };
                    if let Some(rest) = rest {
                        return whole(&mut fs.root_dir().open_file(rest).map_err(bad)?);
                    }
                }
                Err(format!("{name}: not found"))
            }
        }
    }
}

/// Counts what is read.
struct Count<'a>(&'a mut dyn Read, u64);

impl Read for Count<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(b)?;
        self.1 += n as u64;
        Ok(n)
    }
}

// ── FAT ──

/// A partition of the image, read-only, read ahead in pieces.
struct Part {
    img: Img,
    start: u64,
    len: u64,
    pos: u64,
    cache: Vec<u8>,
    at: u64,
}

const AHEAD: u64 = 64 * 1024;

impl Read for Part {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        if self.pos < self.at || self.pos >= self.at + self.cache.len() as u64 {
            self.at = self.pos / AHEAD * AHEAD;
            self.cache.clear();
            self.img.seek(SeekFrom::Start(self.start + self.at))?;
            (&mut self.img).take(AHEAD.min(self.len - self.at)).read_to_end(&mut self.cache)?;
        }
        let have = self.cache.get((self.pos - self.at) as usize..).unwrap_or(&[]);
        let n = have.len().min(buf.len());
        buf[..n].copy_from_slice(&have[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Write for Part {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::PermissionDenied.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Part {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = p.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

/// The boot sector describes a FAT volume (checked before fatfs, which trusts these numbers).
fn is_fat(b: &[u8]) -> bool {
    let w = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
    let d = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
    let (sector, cluster) = (w(11), b[13] as u64);
    let per_fat = if w(22) != 0 { w(22) } else { d(36) };
    let total = if w(19) != 0 { w(19) } else { d(32) };
    let meta = w(14) + b[16] as u64 * per_fat + (w(17) * 32).div_ceil(sector.max(1));
    matches!(b[0], 0xEB | 0xE9) && b[510..512] == [0x55, 0xAA] && matches!(sector, 512 | 1024 | 2048 | 4096) && cluster.is_power_of_two() && w(14) > 0 && matches!(b[16], 1 | 2) && per_fat > 0 && meta + cluster <= total
}

fn fat(img: &Img, head: &[u8; 512]) -> Result<Option<Vec<(String, Fat)>>, String> {
    let open = |start: u64, len: u64| -> Result<Fat, String> {
        let part = Part { img: img.try_clone().map_err(bad)?, start, len, pos: 0, cache: vec![], at: 0 };
        Fat::new(part, fatfs::FsOptions::new().update_accessed_date(false)).map_err(bad)
    };
    if is_fat(head) {
        return Ok(Some(vec![(String::new(), open(0, img.size())?)]));
    }
    if head[510..512] != [0x55, 0xAA] {
        return Ok(None);
    }
    let mut found = vec![];
    for (i, e) in head[446..510].chunks_exact(16).enumerate() {
        let n = |o: usize| u32::from_le_bytes(e[o..o + 4].try_into().unwrap()) as u64 * 512;
        let (start, len) = (n(8), n(12).min(img.size().saturating_sub(n(8))));
        let mut b = [0u8; 512];
        let mut f = img.try_clone().map_err(bad)?;
        if e[4] != 0 && len >= 512 && f.seek(SeekFrom::Start(start)).and_then(|_| f.read_exact(&mut b)).is_ok() && is_fat(&b) {
            found.push((format!("{}", i + 1), open(start, len)?));
        }
    }
    if found.len() == 1 {
        found[0].0.clear();
    }
    Ok(if found.is_empty() { None } else { Some(found) })
}

fn local_time(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> Option<i64> {
    use chrono::TimeZone;
    let t = chrono::NaiveDate::from_ymd_opt(y, mo, d)?.and_hms_opt(h, mi, s)?;
    chrono::Local.from_local_datetime(&t).earliest().map(|t| t.timestamp())
}

fn fat_walk(dir: fatfs::Dir<'_, Part>, pre: &str, depth: u32, add: &mut dyn FnMut(Member)) -> io::Result<()> {
    // a damaged folder could lead back to itself; no real path is this deep
    if depth > 64 {
        return Err(io::Error::other("folders too deep"));
    }
    for e in dir.iter() {
        let e = e?;
        let Some(name) = safe(&e.file_name()) else { continue };
        let path = if pre.is_empty() { name } else { format!("{pre}/{name}") };
        let t = e.modified();
        let mtime = local_time(t.date.year as i32, t.date.month as u32, t.date.day as u32, t.time.hour as u32, t.time.min as u32, t.time.sec as u32);
        add(Member { name: path.clone(), dir: e.is_dir(), size: if e.is_dir() { 0 } else { e.len() }, mtime, pieces: vec![] });
        if e.is_dir() {
            fat_walk(e.to_dir(), &path, depth + 1, add)?;
        }
    }
    Ok(())
}

// ── CD ──

const SECTOR: u64 = 2048;

#[derive(PartialEq, Clone, Copy)]
enum Names {
    Plain,
    Joliet,
    /// Bytes to skip in each record.
    RockRidge(usize),
}

struct Cd {
    img: Img,
    /// Sector size in the file, and where the 2048 bytes are in it.
    raw: (u64, u64),
    /// First sector and size of the root folder.
    root: (u64, u64),
    names: Names,
}

fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}

/// One entry of a folder.
struct Rec {
    name: String,
    dir: bool,
    /// The next record is the next piece of the same file.
    more: bool,
    at: u64,
    size: u64,
    mtime: Option<i64>,
    /// Not shown: a link, or a folder shown elsewhere.
    skip: bool,
}

impl Cd {
    fn open(img: &mut Img) -> Result<Option<Self>, String> {
        let mut raw = None;
        for (size, off) in [(2048u64, 0u64), (2352, 16), (2352, 24), (2336, 8)] {
            let mut b = [0u8; 6];
            if img.seek(SeekFrom::Start(16 * size + off)).and_then(|_| img.read_exact(&mut b)).is_ok() && &b[1..] == b"CD001" {
                raw = Some((size, off));
                break;
            }
        }
        let Some(raw) = raw else { return Ok(None) };
        let mut cd = Self { img: img.try_clone().map_err(bad)?, raw, root: (0, 0), names: Names::Plain };
        let mut joliet = None;
        for s in 16..64 {
            let mut b = [0u8; SECTOR as usize];
            cd.read_at(s, 0, &mut b).map_err(bad)?;
            if &b[1..6] != b"CD001" || b[0] == 255 {
                break;
            }
            let root = (le32(&b, 158) + b[157] as u64, le32(&b, 166));
            if b[0] == 1 && cd.root.1 == 0 {
                cd.root = root;
            } else if b[0] == 2 && b[88..90] == *b"%/" && matches!(b[90], b'@' | b'C' | b'E') {
                joliet = Some(root);
            }
        }
        if cd.root.1 == 0 {
            return Err(bad("no root folder"));
        }
        // the "." of the root says when there are Rock Ridge names
        let mut b = [0u8; 256];
        cd.read_at(cd.root.0, 0, &mut b).map_err(bad)?;
        let (len, sys) = (b[0] as usize, 33 + b[32] as usize + (b[32] as usize + 1) % 2);
        if len >= sys + 7 && &b[sys..sys + 2] == b"SP" {
            cd.names = Names::RockRidge(b[sys + 6] as usize);
        } else if let Some(j) = joliet {
            (cd.root, cd.names) = (j, Names::Joliet);
        }
        Ok(Some(cd))
    }

    fn read_at(&mut self, sector: u64, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let (mut sector, mut off, mut done) = (sector + off / SECTOR, off % SECTOR, 0);
        while done < buf.len() {
            // plain sectors follow each other: all at once
            let n = if self.raw.0 == SECTOR { buf.len() - done } else { (buf.len() - done).min((SECTOR - off) as usize) };
            self.img.seek(SeekFrom::Start(sector * self.raw.0 + self.raw.1 + off))?;
            self.img.read_exact(&mut buf[done..done + n])?;
            done += n;
            sector += 1;
            off = 0;
        }
        Ok(())
    }

    fn folder(&mut self, at: u64, size: u64) -> io::Result<Vec<Rec>> {
        if size > self.img.size().min(64 << 20) {
            return Err(io::Error::other("folder size"));
        }
        let mut b = vec![0u8; size as usize];
        self.read_at(at, 0, &mut b)?;
        let (mut out, mut p) = (vec![], 0);
        while p < b.len() {
            let len = b[p] as usize;
            // records do not cross sectors
            if len == 0 {
                p = (p / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            let Some(r) = b.get(p..p + len).filter(|r| len >= 34 && 33 + r[32] as usize <= len) else {
                return Err(io::Error::other("folder record"));
            };
            p += len;
            // "." and ".."; 4: associated file (a Mac resource fork)
            if (r[32] == 1 && r[33] < 2) || r[25] & 4 != 0 {
                continue;
            }
            if let Some(r) = self.record(r)? {
                out.push(r);
            }
        }
        Ok(out)
    }

    fn record(&mut self, r: &[u8]) -> io::Result<Option<Rec>> {
        let n = r[32] as usize;
        let id = &r[33..33 + n];
        let mut name = if self.names == Names::Joliet {
            String::from_utf16_lossy(&id.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>())
        } else {
            text(id)
        };
        // "NAME.;1"
        if let Some((s, v)) = name.rsplit_once(';') {
            if v.bytes().all(|c| c.is_ascii_digit()) {
                name = s.strip_suffix('.').unwrap_or(s).to_string();
            }
        }
        let t = &r[18..25];
        let mtime = chrono::NaiveDate::from_ymd_opt(1900 + t[0] as i32, t[1] as u32, t[2] as u32)
            .and_then(|d| d.and_hms_opt(t[3] as u32, t[4] as u32, t[5] as u32))
            .map(|d| d.and_utc().timestamp() - (t[6] as i8) as i64 * 900);
        let mut rec = Rec { name: String::new(), dir: r[25] & 2 != 0, more: r[25] & 0x80 != 0, at: le32(r, 2) + r[1] as u64, size: le32(r, 10), mtime, skip: false };
        if let Names::RockRidge(skip) = self.names {
            let mut long = vec![];
            let mut area = r.get(33 + n + (n + 1) % 2 + skip..).unwrap_or(&[]).to_vec();
            // the area can go on elsewhere; not forever
            for _ in 0..32 {
                let mut next = None;
                let mut a = &area[..];
                while a.len() >= 4 && a[2] >= 4 && a[2] as usize <= a.len() {
                    let (e, rest) = a.split_at(a[2] as usize);
                    match &e[..2] {
                        b"NM" if e.len() > 5 && e[4] & 6 == 0 => long.extend(&e[5..]),
                        b"SL" | b"RE" => rec.skip = true,
                        b"CL" if e.len() >= 8 => {
                            // a deep folder that was moved: it is there
                            rec.at = le32(e, 4);
                            let mut b = [0u8; 34];
                            self.read_at(rec.at, 0, &mut b)?;
                            (rec.dir, rec.size) = (true, le32(&b, 10));
                        }
                        b"CE" if e.len() >= 28 => next = Some((le32(e, 4), le32(e, 12), le32(e, 20))),
                        b"ST" => break,
                        _ => {}
                    }
                    a = rest;
                }
                let Some((at, off, len)) = next.filter(|n| n.2 <= 1 << 16) else { break };
                area = vec![0; len as usize];
                self.read_at(at, off, &mut area)?;
            }
            if !long.is_empty() {
                name = text(&long);
            }
        }
        Ok(safe(&name).map(|name| Rec { name, ..rec }))
    }

    fn members(&mut self, add: &mut dyn FnMut(Member)) -> Result<(), String> {
        let mut seen = HashSet::from([self.root.0]);
        let mut todo = vec![(self.root, String::new())];
        while let Some(((at, size), pre)) = todo.pop() {
            let mut pieces = vec![];
            for r in self.folder(at, size).map_err(bad)? {
                if r.skip {
                    continue;
                }
                if !r.dir {
                    pieces.push((r.at, r.size));
                    if r.more {
                        continue;
                    }
                }
                let name = format!("{pre}{}", r.name);
                let pieces = std::mem::take(&mut pieces);
                add(Member { name: name.clone(), dir: r.dir, size: pieces.iter().map(|p| p.1).sum(), mtime: r.mtime, pieces });
                if r.dir && seen.insert(r.at) {
                    todo.push(((r.at, r.size), format!("{name}/")));
                }
            }
        }
        Ok(())
    }
}

/// UTF-8, else Latin-1.
fn text(b: &[u8]) -> String {
    std::str::from_utf8(b).map(str::to_string).unwrap_or_else(|_| b.iter().map(|c| *c as char).collect())
}

struct CdFile<'a> {
    cd: &'a mut Cd,
    pieces: Vec<(u64, u64)>,
    /// In the first piece.
    at: u64,
}

impl Read for CdFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(&(sector, len)) = self.pieces.first() {
            let n = (len - self.at).min(buf.len() as u64) as usize;
            if len > self.at {
                self.cd.read_at(sector, self.at, &mut buf[..n])?;
                self.at += n as u64;
                return Ok(n);
            }
            self.pieces.remove(0);
            self.at = 0;
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{extract, list, stat, walk};

    fn both(v: u32) -> Vec<u8> {
        [v.to_le_bytes(), v.to_be_bytes()].concat()
    }

    /// A folder record: a name, its sector, size and flags, with Rock Ridge fields.
    fn rec(name: &[u8], at: u32, size: u32, flags: u8, sys: &[u8]) -> Vec<u8> {
        let mut r = vec![0, 0];
        r.extend(both(at));
        r.extend(both(size));
        r.extend([100, 1, 2, 12, 0, 0, 4, flags, 0, 0, 1, 0, 0, 1, name.len() as u8]);
        r.extend(name);
        if name.len() % 2 == 0 {
            r.push(0);
        }
        r.extend(sys);
        if r.len() % 2 == 1 {
            r.push(0);
        }
        r[0] = r.len() as u8;
        r
    }

    /// Sectors 16: volume, 17: Joliet volume or end, 20: root, 21: folder, 22–23: file, 24: Joliet root.
    fn cd(rock: bool, joliet: bool) -> Vec<u8> {
        let mut d = vec![0u8; 26 * 2048];
        let mut put = |s: usize, b: &[u8]| d[s * 2048..s * 2048 + b.len()].copy_from_slice(b);
        let nm = |n: &str| if rock { [&[b'N', b'M', 5 + n.len() as u8, 1, 0][..], n.as_bytes()].concat() } else { vec![] };
        for (s, kind, root) in [(16, 1u8, 20), (17, if joliet { 2 } else { 255 }, 24), (18, 255, 0)] {
            let mut v = vec![0u8; 2048];
            v[0] = kind;
            v[1..6].copy_from_slice(b"CD001");
            v[156..190].copy_from_slice(&rec(&[0], root, 2048, 2, &[]));
            if kind == 2 {
                v[88..91].copy_from_slice(b"%/E");
            }
            put(s, &v);
        }
        let sp: &[u8] = if rock { &[b'S', b'P', 7, 1, 0xBE, 0xEF, 0] } else { &[] };
        let dots = |at, sys: &[u8]| [rec(&[0], at, 2048, 2, sys), rec(&[1], 20, 2048, 2, &[])].concat();
        put(20, &[dots(20, sp), rec(b"DATA", 21, 2048, 2, &nm("Data files")), rec(b"README.;1", 22, 5, 0, &nm("ReadMe"))].concat());
        // one file in two pieces, and a folder that leads back up
        put(21, &[dots(21, &[]), rec(b"BIG.BIN;1", 22, 2048, 0x80, &nm("big.bin")), rec(b"BIG.BIN;1", 23, 10, 0, &nm("big.bin")), rec(b"LOOP", 20, 2048, 2, &nm("loop"))].concat());
        put(22, b"hello");
        put(23, b"0123456789");
        let u: Vec<u8> = "Árvíz.txt".encode_utf16().flat_map(|c| c.to_be_bytes()).collect();
        put(24, &[dots(24, &[]), rec(&u, 22, 5, 0, &[])].concat());
        d
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("filestar-image-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(p: &Path) -> Vec<String> {
        walk(p, "").unwrap().into_iter().map(|w| w.rel).collect()
    }

    #[test]
    fn cds() {
        let d = dir("cd");
        let p = d.join("a.iso");
        std::fs::write(&p, cd(false, false)).unwrap();
        assert_eq!(names(&p), ["DATA", "DATA/BIG.BIN", "DATA/LOOP", "README"]);
        std::fs::write(d.join("b.iso"), cd(false, true)).unwrap();
        assert_eq!(names(&d.join("b.iso")), ["Árvíz.txt"]);
        // Rock Ridge before Joliet; raw sectors in an .img
        let raw: Vec<u8> = cd(true, true).chunks(2048).flat_map(|s| [&[9u8; 16][..], s, &[9; 288]].concat()).collect();
        let r = d.join("c.img");
        std::fs::write(&r, raw).unwrap();
        assert_eq!(names(&r), ["Data files", "Data files/big.bin", "Data files/loop", "ReadMe"]);
        // 2000-01-02 12:00 at UTC+1
        assert_eq!(stat(&r, "ReadMe"), (true, false, 5, Some(946_810_800)));
        for (img, name) in [(&p, "DATA/BIG.BIN"), (&r, "Data files/big.bin")] {
            extract(img, name, &d.join("big")).unwrap();
            let b = std::fs::read(d.join("big")).unwrap();
            assert_eq!((b.len(), &b[..5], &b[2048..]), (2058, &b"hello"[..], &b"0123456789"[..]));
        }
        extract(&r, "", &d.join("all")).unwrap();
        assert_eq!(std::fs::read(d.join("all/ReadMe")).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fat_images() {
        let d = dir("fat");
        for (k, mb, parts) in [(0, 1, 0u64), (1, 20, 0), (2, 40, 1), (3, 30, 2)] {
            let p = d.join(format!("{k}.img"));
            let f = File::options().read(true).write(true).create_new(true).open(&p).unwrap();
            f.set_len(mb << 20).unwrap();
            let (start, each) = if parts == 0 { (0, mb << 20) } else { (1 << 20, ((mb - 1) << 20) / parts) };
            for i in 0..parts.max(1) {
                let mut v = vec![0u8; each as usize];
                fatfs::format_volume(Cursor::new(&mut v[..]), fatfs::FormatVolumeOptions::new()).unwrap();
                {
                    let fs = fatfs::FileSystem::new(Cursor::new(&mut v[..]), fatfs::FsOptions::new()).unwrap();
                    fs.root_dir().create_dir("Long folder name").unwrap();
                    fs.root_dir().create_file("Long folder name/árvíz.txt").unwrap().write_all(&[i as u8 + 1; 70_000]).unwrap();
                }
                let mut f = &f;
                f.seek(SeekFrom::Start(start + i * each)).unwrap();
                f.write_all(&v).unwrap();
                if parts > 0 {
                    let mut e = vec![0u8, 0, 0, 0, 6, 0, 0, 0];
                    e.extend((((start + i * each) / 512) as u32).to_le_bytes());
                    e.extend(((each / 512) as u32).to_le_bytes());
                    f.seek(SeekFrom::Start(446 + i * 16)).unwrap();
                    f.write_all(&e).unwrap();
                    f.seek(SeekFrom::Start(510)).unwrap();
                    f.write_all(&[0x55, 0xAA]).unwrap();
                }
            }
            drop(f);
            let pre = if parts == 2 { "2/" } else { "" };
            extract(&p, &format!("{pre}Long folder name"), &d.join("out")).unwrap();
            assert_eq!(std::fs::read(d.join("out/árvíz.txt")).unwrap(), vec![parts.max(1) as u8; 70_000]);
            assert_eq!(names(&p).len(), if parts == 2 { 6 } else { 2 });
            assert!(stat(&p, &format!("{pre}Long folder name/árvíz.txt")).3.is_some());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn amiga_and_unknown() {
        let d = dir("ami");
        let s = |n: &str| d.join(n).display().to_string();
        crate::adf::create(&s("a.adf"), "W", true, false).unwrap();
        crate::adf::local_change(&d.join("a.adf"), |v| v.write_file("S/x", b"1", None).or_else(|_| v.mkdir("S").and_then(|_| v.write_file("S/x", b"1", None)))).unwrap();
        crate::hdf::create(&s("h.hdf"), "S", 8).unwrap();
        crate::hdf::local(&d.join("h.hdf"), true, |h| h.write_file("DH0/y", b"22", None)).unwrap();
        for (from, to, want) in [("a.adf", "a.img", "S/x"), ("h.hdf", "h.img", "DH0/y")] {
            std::fs::rename(d.join(from), d.join(to)).unwrap();
            assert!(names(&d.join(to)).contains(&want.to_string()));
            extract(&d.join(to), want, &d.join("o")).unwrap();
        }
        assert_eq!(std::fs::read(d.join("o")).unwrap(), b"22");
        for b in [vec![], vec![0; 100], vec![0; 100_000], vec![0xAA; 100_000]] {
            std::fs::write(d.join("z.img"), b).unwrap();
            assert!(list(&d.join("z.img"), "").is_err());
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
