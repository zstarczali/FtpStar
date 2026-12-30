//! Amiga hard disk images (.hdf, .vhd): with a partition table (RDB), where every
//! partition is a folder of the root ("DH0/S/Startup-Sequence"), or without one
//! (a "hardfile": one file system in the whole file).
//!
//! The formats are read and written by crates: amiga-rdb (partition table),
//! amiga-ffs (OFS / FFS, read and write) and fs-amiga (PFS3 and SFS, here only
//! read). Unlike the floppy images, a hard disk is changed in place: it can be
//! gigabytes. amiga-ffs orders its writes so that an interruption leaves lost
//! blocks at worst, never a block with two owners.

use crate::adf::{amiga_date, amiga_name_max, host_name, now, protection, unix_date, Info, EPOCH};
use crate::cbm::image_lock;
use crate::conn::WalkItem;
use crate::settings::tr;
use crate::vhd::Img;
use crate::xfer::{sort_entries, Entry};
use amiga_ffs::{BlockSink, BlockSource, DateStamp, EntryKind, MetaUpdate, Metadata, Mutator, Variant, Volume};
use disk_core::entry::FileEntry;
use disk_core::filesystem::Filesystem;
use fs_amiga::{pfs3::Pfs3Filesystem, sfs::SfsFilesystem};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// Blocks are read ahead in pieces of this size.
const AHEAD: usize = 64 * 1024;

/// A run of blocks of the image file: the whole disk, or one partition.
pub struct Dev {
    file: Img,
    start: u64,
    blocks: u64,
    bs: usize,
    cache: Vec<u8>,
    /// Where `cache` starts, from `start`.
    at: u64,
}

impl Dev {
    fn new(file: Img, start: u64, blocks: u64, bs: usize) -> Self {
        Self { file, start, blocks, bs, cache: vec![], at: 0 }
    }

    fn check(&self, lba: u64, len: usize) -> io::Result<u64> {
        if lba >= self.blocks || len != self.bs {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("block {lba} is outside the partition")));
        }
        Ok(lba * self.bs as u64)
    }
}

impl BlockSource for Dev {
    type Error = io::Error;
    fn block_size(&self) -> usize {
        self.bs
    }
    fn read_block(&mut self, lba: u64, buf: &mut [u8]) -> io::Result<()> {
        let pos = self.check(lba, buf.len())?;
        if pos < self.at || pos + self.bs as u64 > self.at + self.cache.len() as u64 {
            self.at = pos;
            self.cache.clear();
            self.file.seek(SeekFrom::Start(self.start + pos))?;
            let want = (AHEAD as u64).min(self.blocks * self.bs as u64 - pos);
            (&mut self.file).take(want).read_to_end(&mut self.cache)?;
            if self.cache.len() < self.bs {
                self.cache.clear();
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        let o = (pos - self.at) as usize;
        buf.copy_from_slice(&self.cache[o..o + self.bs]);
        Ok(())
    }
    fn block_count(&self) -> Option<u64> {
        Some(self.blocks)
    }
}

impl BlockSink for Dev {
    type Error = io::Error;
    fn block_size(&self) -> usize {
        self.bs
    }
    fn write_block(&mut self, lba: u64, buf: &[u8]) -> io::Result<()> {
        let pos = self.check(lba, buf.len())?;
        if pos + self.bs as u64 > self.at && pos < self.at + self.cache.len() as u64 {
            self.cache.clear();
        }
        self.file.seek(SeekFrom::Start(self.start + pos))?;
        self.file.write_all(buf)
    }
    fn block_count(&self) -> Option<u64> {
        Some(self.blocks)
    }
}

/// The partition table reader wants its own trait for the same thing.
struct Disk(Dev, bool);

/// 0 for a good RDSK block.
fn rdsk_sum(b: &[u8]) -> u32 {
    let longs = u32::from_be_bytes(b[4..8].try_into().unwrap()) as usize;
    b.chunks_exact(4).take(longs).fold(0, |s, w| s.wrapping_add(u32::from_be_bytes(w.try_into().unwrap())))
}

impl amiga_rdb::BlockSource for Disk {
    type Error = io::Error;
    fn block_size(&self) -> usize {
        self.0.bs
    }
    fn read_block(&mut self, lba: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_block(lba, buf)?;
        // true: without the lists of file systems and bad blocks, which are not needed here
        if self.1 && buf.len() >= 256 && &buf[..4] == b"RDSK" && rdsk_sum(buf) == 0 {
            buf[24..28].fill(0xff);
            buf[32..36].fill(0xff);
            amiga_rdb::seal_checksum(buf, 64).map_err(|e| io::Error::other(format!("{e:?}")))?;
        }
        Ok(())
    }
    fn block_count(&self) -> Option<u64> {
        Some(self.0.blocks)
    }
}

impl amiga_rdb::BlockSink for Disk {
    type Error = io::Error;
    fn block_size(&self) -> usize {
        self.0.bs
    }
    fn write_block(&mut self, lba: u64, buf: &[u8]) -> io::Result<()> {
        self.0.write_block(lba, buf)
    }
    fn block_count(&self) -> Option<u64> {
        Some(self.0.blocks)
    }
}

#[derive(Clone, Debug)]
struct Part {
    /// Its folder name ("DH0").
    name: String,
    /// In bytes.
    start: u64,
    len: u64,
    /// Block size of the file system.
    bs: usize,
    reserved: u64,
    dos_type: u32,
}

pub struct Hdf {
    file: Img,
    size: u64,
    parts: Vec<Part>,
    /// It has a partition table: the root lists the partitions.
    rdb: bool,
}

type Reader = BufReader<Img>;

/// The file system of a partition, opened for reading.
enum Fs {
    Ffs(Box<Volume<Dev>>),
    Other(Box<dyn Filesystem>),
}

/// A file or folder of a partition.
#[derive(Clone)]
struct Node {
    entry: Entry,
    /// FFS: the header block.
    lba: u64,
    /// PFS3 / SFS
    other: Option<FileEntry>,
}

fn bad(e: impl std::fmt::Display) -> String {
    tr(&format!("Hiba az Amiga lemezképen: {e}"), &format!("Error in the Amiga disk image: {e}"))
}

fn not_found(path: &str) -> String {
    format!("not found: {path}")
}

/// "DOS\3", "PFS\3"
fn type_name(t: u32) -> String {
    t.to_be_bytes().iter().map(|b| if b.is_ascii_graphic() { (*b as char).to_string() } else { format!("\\{b}") }).collect()
}

/// The errors of a change the user can do something about get their own text.
fn change_error(e: amiga_ffs::MutateError<io::Error>) -> String {
    use amiga_ffs::{AllocError, MutateError as M};
    match e {
        M::Alloc(AllocError::VolumeFull { .. }) => tr("A partíció megtelt.", "The partition is full."),
        M::Alloc(AllocError::BitmapInvalid) => tr(
            "A partíció foglaltsági térképe érvénytelen, ezért a FileStar nem ír rá. Indítsd el vele az Amigát (vagy emulátort): az AmigaDOS kijavítja.",
            "The partition's block bitmap is not valid, so FileStar does not write to it. Start the Amiga (or an emulator) with it: AmigaDOS repairs it.",
        ),
        M::LinkedTo { .. } => tr("Hard link tartozik hozzá, itt nem törölhető.", "It has a hard link, it cannot be deleted here."),
        e => bad(e),
    }
}

fn date(unix: i64) -> DateStamp {
    let (days, mins, ticks) = amiga_date(unix);
    DateStamp { days, mins, ticks }
}

fn parts_of(path: &str) -> Vec<&str> {
    path.split('/').filter(|p| !p.is_empty()).collect()
}

fn folder(name: String, perms: Option<String>) -> Entry {
    Entry { name, dir: true, size: 0, mtime: None, perms, link: false }
}

/// A name PFS3 / SFS gave as text, for the host ("AUX" → "{41}UX").
fn host_text(name: &str) -> String {
    host_name(&name.chars().map(|c| if (c as u32) < 256 { c as u32 as u8 } else { b'?' }).collect::<Vec<_>>())
}

impl Fs {
    fn root(&mut self) -> Result<Node, String> {
        Ok(match self {
            Fs::Ffs(v) => Node { entry: folder(String::new(), None), lba: v.root_lba(), other: None },
            Fs::Other(f) => Node { entry: folder(String::new(), None), lba: 0, other: Some(f.root().map_err(bad)?) },
        })
    }

    fn ffs_node(v: &mut Volume<Dev>, dir: u64, e: amiga_ffs::Entry) -> Result<Node, String> {
        // a folder below itself would make every walk endless
        if e.kind == EntryKind::Directory && e.parent as u64 != dir {
            return Err(bad(format!("folder in block {}", e.lba)));
        }
        let size = match e.kind {
            EntryKind::File => e.byte_size,
            EntryKind::LinkFile => v.resolve_link(&e).map(|t| t.byte_size).unwrap_or(0),
            _ => 0,
        };
        let entry = Entry {
            name: host_name(&e.name),
            dir: e.kind == EntryKind::Directory,
            size: size as u64,
            mtime: unix_date(e.date.days, e.date.mins, e.date.ticks),
            perms: Some(protection(e.protection)),
            link: !matches!(e.kind, EntryKind::File | EntryKind::Directory),
        };
        Ok(Node { entry, lba: e.lba, other: None })
    }

    fn children(&mut self, dir: &Node) -> Result<Vec<Node>, String> {
        match self {
            Fs::Ffs(v) => v.read_dir(dir.lba).map_err(bad)?.into_iter().map(|e| Self::ffs_node(v, dir.lba, e)).collect(),
            Fs::Other(f) => {
                let list = f.list_directory(dir.other.as_ref().ok_or("not a folder")?).map_err(bad)?;
                Ok(list
                    .into_iter()
                    .map(|e| {
                        // links are listed, not followed: a folder link could lead back up
                        let link = e.link_target_cnid.is_some() || e.is_symlink();
                        let mtime = match (e.amiga_date, e.modified_unix) {
                            (Some((d, m, t)), _) => unix_date(d.max(0) as u32, m.max(0) as u32, t.max(0) as u32),
                            (None, Some(u)) => {
                                let s = (u as i64 - EPOCH).max(0) as u64;
                                unix_date((s / 86400) as u32, (s % 86400 / 60) as u32, (s % 60 * 50) as u32)
                            }
                            _ => None,
                        };
                        let entry = Entry { name: host_text(&e.name), dir: e.is_directory() && !link, size: if link { 0 } else { e.size }, mtime, perms: e.amiga_protection.map(protection), link };
                        Node { entry, lba: 0, other: Some(e) }
                    })
                    .collect())
            }
        }
    }

    /// The entry at a path in the partition; "" is its root.
    fn find(&mut self, path: &[&str]) -> Result<Node, String> {
        let mut cur = self.root()?;
        for p in path {
            if !cur.entry.dir {
                return Err(not_found(&path.join("/")));
            }
            let next = match self {
                Fs::Ffs(v) => {
                    let name = amiga_name_max(p, v.max_name_len())?;
                    match v.lookup(cur.lba, &name).map_err(bad)? {
                        Some(e) => Some(Self::ffs_node(v, cur.lba, e)?),
                        None => None,
                    }
                }
                Fs::Other(_) => {
                    let want = host_text(p).to_lowercase();
                    self.children(&cur)?.into_iter().find(|n| n.entry.name.to_lowercase() == p.to_lowercase() || n.entry.name.to_lowercase() == want)
                }
            };
            cur = next.ok_or_else(|| not_found(&path.join("/")))?;
        }
        Ok(cur)
    }

    fn read(&mut self, n: &Node) -> Result<Vec<u8>, String> {
        if n.entry.dir {
            return Err(tr("Ez egy mappa.", "This is a folder."));
        }
        let link = || tr(&format!("Hivatkozás, nem másolható: {}", n.entry.name), &format!("A link, it cannot be copied: {}", n.entry.name));
        match self {
            Fs::Ffs(v) => {
                let mut e = v.entry_at(n.lba).map_err(bad)?;
                if e.kind == EntryKind::LinkFile {
                    e = v.resolve_link(&e).map_err(bad)?;
                }
                if e.kind != EntryKind::File {
                    return Err(link());
                }
                v.read_file(e.lba).map_err(bad)
            }
            Fs::Other(f) => {
                let e = n.other.as_ref().filter(|_| !n.entry.link).ok_or_else(link)?;
                let b = f.read_file(e, usize::MAX).map_err(bad)?;
                if b.len() as u64 != e.size {
                    return Err(bad(format!("{}: {} of {} bytes", n.entry.name, b.len(), e.size)));
                }
                Ok(b)
            }
        }
    }
}

impl Hdf {
    pub fn open(img: &Path, write: bool) -> Result<Self, String> {
        let err = |e: io::Error| format!("{}: {e}", img.display());
        let file = File::options().read(true).write(write).open(img).map_err(err)?;
        let file = Img::open(file)?;
        let size = file.size();
        let mut me = Self { file, size, parts: vec![], rdb: false };
        let mut head = [0u8; 8];
        me.dup()?.read_exact(&mut head).map_err(err)?;
        let whole = |dos_type| Part { name: String::new(), start: 0, len: size, bs: 512, reserved: 2, dos_type };
        let magic = u32::from_be_bytes(head[..4].try_into().unwrap());
        // a table first: old data of an unpartitioned disk may still be in front of it
        let table = |file, brief| amiga_rdb::Rdb::parse(&mut Disk(Dev::new(file, 0, size / 512, 512), brief));
        let table = table(me.dup()?, false).or(table(me.dup()?, true));
        match table {
            Ok(t) => {
                me.rdb = true;
                for p in &t.partitions {
                    let base = host_text(&p.name);
                    let mut name = if base.is_empty() { "?".to_string() } else { base.clone() };
                    let mut k = 2;
                    while me.parts.iter().any(|x| x.name.eq_ignore_ascii_case(&name)) {
                        name = format!("{base}~{k}");
                        k += 1;
                    }
                    let per = p.envec_raw.get(4).copied().unwrap_or(1).max(1) as usize;
                    me.parts.push(Part {
                        name,
                        start: p.start_lba.saturating_mul(t.block_bytes as u64),
                        len: p.block_len.saturating_mul(t.block_bytes as u64),
                        bs: (p.size_block_longs as usize).saturating_mul(4).saturating_mul(per),
                        reserved: p.reserved as u64,
                        dos_type: p.dos_type,
                    });
                }
            }
            Err(_) if matches!(&head[..3], b"DOS" | b"PFS" | b"SFS" | b"PDS" | b"muF" | b"muA" | b"muP" | b"AFS") => me.parts.push(whole(magic)),
            Err(e) if &head[..4] == b"RDSK" => return Err(bad(e)),
            Err(_) if &head[..6] == b"RS-IDE" => {
                return Err(tr(
                    "Ez nem Amiga, hanem ZX Spectrum (RS-IDE) merevlemez-kép. Próbáld ZX Spectrum Next SD kapcsolattal megnyitni.",
                    "This is not an Amiga but a ZX Spectrum (RS-IDE) hard disk image. Try opening it with a ZX Spectrum Next SD connection.",
                ))
            }
            Err(_) => {
                return Err(tr(
                    "Ebben a lemezképben nincs Amiga partíciós tábla (RDB) vagy ismert Amiga fájlrendszer.",
                    "There is no Amiga partition table (RDB) or known Amiga file system in this image.",
                ))
            }
        }
        Ok(me)
    }

    fn dup(&self) -> Result<Img, String> {
        self.file.try_clone().map_err(|e| e.to_string())
    }

    /// The partition of a path and the rest of it; None for the list of partitions.
    fn place<'a>(&self, path: &'a str) -> Result<Option<(&Part, Vec<&'a str>)>, String> {
        let mut p = parts_of(path);
        if !self.rdb {
            return Ok(Some((&self.parts[0], p)));
        }
        if p.is_empty() {
            return Ok(None);
        }
        let name = p.remove(0);
        let part = self.parts.iter().find(|x| x.name.eq_ignore_ascii_case(name)).ok_or_else(|| not_found(path))?;
        Ok(Some((part, p)))
    }

    fn volume(&self, p: &Part) -> Result<Volume<Dev>, String> {
        let bs = p.bs;
        if !(512..=32768).contains(&bs) || !bs.is_power_of_two() {
            return Err(bad(format!("{}: block size {bs}", p.name)));
        }
        let blocks = p.len / bs as u64;
        // the size of a hardfile is a whole number of "cylinders" for the Amiga, 32 blocks in WinUAE
        let counts = if self.rdb { vec![blocks] } else { vec![blocks, blocks / 32 * 32] };
        let mut last = String::new();
        for n in counts {
            let mut dev = Dev::new(self.dup()?, p.start, n, bs);
            let boot = amiga_ffs::read_boot_dostype(&mut dev).map_err(bad)?;
            // an unformatted-looking boot block is common on hard disks: then the table says what it is
            let expect = if Variant::from_dostype(boot).is_some() { None } else { Variant::from_dostype(p.dos_type) };
            match Volume::open_with(dev, expect, n, p.reserved) {
                Ok(v) => return Ok(v),
                Err(e) => last = bad(e),
            }
        }
        Err(last)
    }

    fn fs(&self, p: &Part) -> Result<Fs, String> {
        let mut r = Reader::new(self.dup()?);
        if fs_amiga::pfs3::looks_like_pfs3(&mut r, p.start) {
            return Ok(Fs::Other(Box::new(Pfs3Filesystem::open_within(r, p.start, p.len).map_err(bad)?)));
        }
        if fs_amiga::sfs::looks_like_sfs(&mut r, p.start) {
            return Ok(Fs::Other(Box::new(SfsFilesystem::open_within(r, p.start, p.len).map_err(bad)?)));
        }
        if Variant::from_dostype(p.dos_type).is_none() && Variant::from_dostype(self.magic(p)?).is_none() {
            return Err(tr(
                &format!("A partíció nincs formázva, vagy ismeretlen a fájlrendszere ({}).", type_name(p.dos_type)),
                &format!("The partition is not formatted, or its file system is unknown ({}).", type_name(p.dos_type)),
            ));
        }
        Ok(Fs::Ffs(Box::new(self.volume(p)?)))
    }

    fn magic(&self, p: &Part) -> Result<u32, String> {
        let mut f = self.dup()?;
        let mut b = [0u8; 4];
        f.seek(SeekFrom::Start(p.start)).and_then(|_| f.read_exact(&mut b)).map_err(bad)?;
        Ok(u32::from_be_bytes(b))
    }

    fn part_entry(p: &Part) -> Entry {
        folder(p.name.clone(), Some(type_name(p.dos_type)))
    }

    pub fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        let Some((part, rest)) = self.place(path)? else {
            return Ok(self.parts.iter().map(Self::part_entry).collect());
        };
        let mut fs = self.fs(part)?;
        let dir = fs.find(&rest)?;
        if !dir.entry.dir {
            return Err(tr(&format!("Nem mappa: {path}"), &format!("Not a folder: {path}")));
        }
        let mut v: Vec<Entry> = fs.children(&dir)?.into_iter().map(|n| n.entry).collect();
        sort_entries(&mut v);
        Ok(v)
    }

    pub fn walk(&self, path: &str) -> Result<Vec<WalkItem>, String> {
        let mut out = vec![];
        let mut add = |part: &Part, rest: &[&str], pre: String| -> Result<(), String> {
            let mut fs = self.fs(part)?;
            let mut stack = vec![(fs.find(rest)?, pre)];
            while let Some((dir, pre)) = stack.pop() {
                for n in fs.children(&dir)? {
                    let e = &n.entry;
                    let rel = format!("{pre}{}", e.name);
                    out.push(WalkItem { rel: rel.clone(), dir: e.dir, size: e.size, mtime: e.mtime });
                    if e.dir {
                        stack.push((n, format!("{rel}/")));
                    }
                }
            }
            Ok(())
        };
        match self.place(path)? {
            Some((part, rest)) => add(part, &rest, String::new())?,
            None => {
                for p in &self.parts {
                    add(p, &[], format!("{}/", p.name))?;
                }
                out.extend(self.parts.iter().map(|p| WalkItem { rel: p.name.clone(), dir: true, size: 0, mtime: None }));
            }
        }
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(out)
    }

    pub fn stat(&self, path: &str) -> Option<(bool, u64, Option<i64>)> {
        match self.place(path).ok()? {
            None => Some((true, 0, None)),
            Some((_, rest)) if rest.is_empty() => Some((true, 0, None)),
            Some((part, rest)) => {
                let e = self.fs(part).ok()?.find(&rest).ok()?.entry;
                Some((e.dir, e.size, e.mtime))
            }
        }
    }

    pub fn read_file(&self, path: &str) -> Result<(Vec<u8>, Option<i64>), String> {
        let (part, rest) = self.place(path)?.ok_or_else(|| not_found(path))?;
        let mut fs = self.fs(part)?;
        let n = fs.find(&rest)?;
        Ok((fs.read(&n)?, n.entry.mtime))
    }

    pub fn info(&self, path: &str) -> Result<Info, String> {
        let mut i = Info { kind: "hdf".into(), name: String::new(), fs: String::new(), free: 0, total: 0, block: 512, read_only: false };
        let Some((part, _)) = self.place(path)? else {
            i.fs = "RDB".into();
            i.name = self.parts.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
            return Ok(i);
        };
        match self.fs(part)? {
            Fs::Ffs(mut v) => {
                let k = v.variant();
                i.name = v.root().name.iter().map(|b| *b as char).collect();
                i.fs = format!("{}{}", if k.is_ffs() { "FFS" } else { "OFS" }, if k.has_long_names() { " LongName" } else if k.has_dircache() { " DirCache" } else if k.is_intl() { " Intl" } else { "" });
                i.block = v.block_size() as u32;
                match v.read_bitmap() {
                    Ok(b) => {
                        (i.free, i.total) = (b.free_count() as u32, b.covered_count() as u32);
                        i.read_only = !b.valid();
                    }
                    Err(_) => i.read_only = true,
                }
                i.read_only |= self.writable(part).is_err();
            }
            Fs::Other(f) => {
                i.name = f.volume_label().unwrap_or(&part.name).to_string();
                i.fs = f.fs_type().to_string();
                (i.free, i.total) = ((f.total_size().saturating_sub(f.used_size()) / 512) as u32, (f.total_size() / 512) as u32);
                i.read_only = true;
            }
        }
        Ok(i)
    }

    // ── changes (FFS only) ──

    /// Writing is refused where it could damage something else.
    fn writable(&self, p: &Part) -> Result<(), String> {
        let end = p.start + p.len;
        if end > self.size {
            return Err(tr("A partíció túlnyúlik a képfájl végén, ezért csak olvasható.", "The partition goes past the end of the image file, so it is read-only."));
        }
        if self.parts.iter().any(|o| o.name != p.name && o.start < end && p.start < o.start + o.len) {
            return Err(tr("A lemezkép partíciói átfedik egymást, ezért csak olvasható.", "The partitions of the image overlap, so it is read-only."));
        }
        Ok(())
    }

    fn edit<'a>(&self, path: &'a str) -> Result<(Mutator<Dev>, Vec<&'a str>), String> {
        let top = || tr("A partíciók listája itt nem módosítható. Lépj be egy partícióba.", "The list of partitions cannot be changed here. Open a partition.");
        let (part, rest) = self.place(path).map_err(|e| if parts_of(path).len() < 2 { top() } else { e })?.ok_or_else(top)?;
        self.writable(part)?;
        match self.fs(part)? {
            Fs::Ffs(v) => Ok((Mutator::open(*v).map_err(change_error)?.clock(date(now())), rest)),
            Fs::Other(f) => Err(tr(&format!("A(z) {} partíciók itt csak olvashatók.", f.fs_type()), &format!("{} partitions are read-only here.", f.fs_type()))),
        }
    }

    pub fn mkdir(&self, path: &str) -> Result<(), String> {
        // a partition itself exists already
        if self.rdb && self.place(path).ok().flatten().is_some_and(|(_, r)| r.is_empty()) {
            return Ok(());
        }
        let (mut m, rest) = self.edit(path)?;
        let mut dir = m.volume().root_lba();
        for p in rest {
            let name = amiga_name_max(p, m.max_name_len())?;
            dir = match m.volume().lookup(dir, &name).map_err(bad)? {
                Some(e) if e.kind == EntryKind::Directory => e.lba,
                Some(_) => return Err(exists(path)),
                None => m.create_dir(dir, &name, &Metadata::new().date(date(now()))).map_err(change_error)?,
            };
        }
        Ok(())
    }

    pub fn write_file(&self, path: &str, bytes: &[u8], mtime: Option<i64>) -> Result<(), String> {
        let (mut m, rest) = self.edit(path)?;
        let (dir, name) = parent(&mut m, &rest, path)?;
        let when = date(mtime.filter(|t| *t >= EPOCH).unwrap_or_else(now));
        match m.volume().lookup(dir, &name).map_err(bad)? {
            None => {
                m.create_file(dir, &name, &Metadata::new().date(when), bytes).map_err(change_error)?;
            }
            Some(old) if old.kind == EntryKind::File => {
                // in place: a full disk is noticed before anything is changed, and links and the comment stay
                m.write_file(dir, &name, 0, bytes).map_err(change_error)?;
                m.truncate(dir, &name, bytes.len() as u64).map_err(change_error)?;
                m.set_metadata(old.lba, &MetaUpdate::new().date(when).protection(old.protection & !0x10)).map_err(change_error)?;
            }
            Some(_) => return Err(exists(path)),
        }
        Ok(())
    }

    /// Deletes a file, or a folder with everything in it.
    pub fn remove(&self, path: &str) -> Result<(), String> {
        let (mut m, rest) = self.edit(path)?;
        let (dir, name) = parent(&mut m, &rest, path)?;
        let e = m.volume().lookup(dir, &name).map_err(bad)?.ok_or_else(|| not_found(path))?;
        remove_entry(&mut m, dir, &e)
    }

    /// Renames or moves within a partition; false when `to` is in another one.
    pub fn rename(&self, from: &str, to: &str, replace: bool) -> Result<bool, String> {
        let same = match (self.place(from)?, self.place(to)?) {
            (Some((a, _)), Some((b, _))) => a.name == b.name,
            _ => false,
        };
        if !same && parts_of(from).len() > 1 && parts_of(to).len() > 1 {
            return Ok(false);
        }
        let (mut m, a) = self.edit(from)?;
        let b = self.edit(to)?.1;
        let (d1, n1) = parent(&mut m, &a, from)?;
        let (d2, n2) = parent(&mut m, &b, to)?;
        let src = m.volume().lookup(d1, &n1).map_err(bad)?.ok_or_else(|| not_found(from))?;
        if let Some(old) = m.volume().lookup(d2, &n2).map_err(bad)?.filter(|o| o.lba != src.lba) {
            if !replace || old.kind == EntryKind::Directory || src.kind == EntryKind::Directory {
                return Err(exists(to));
            }
            m.delete(d2, &n2).map_err(change_error)?;
        }
        m.rename(d1, &n1, d2, &n2).map_err(change_error)?;
        Ok(true)
    }
}

fn exists(path: &str) -> String {
    tr(&format!("Már létezik: {path}"), &format!("Already exists: {path}"))
}

/// The folder a path is in, and its last name.
fn parent(m: &mut Mutator<Dev>, rest: &[&str], path: &str) -> Result<(u64, Vec<u8>), String> {
    let (last, dirs) = rest.split_last().ok_or_else(|| not_found(path))?;
    let max = m.max_name_len();
    let mut dir = m.volume().root_lba();
    for p in dirs {
        let e = m.volume().lookup(dir, &amiga_name_max(p, max)?).map_err(bad)?.filter(|e| e.kind == EntryKind::Directory);
        dir = e.ok_or_else(|| not_found(path))?.lba;
    }
    Ok((dir, amiga_name_max(last, max)?))
}

fn remove_entry(m: &mut Mutator<Dev>, dir: u64, e: &amiga_ffs::Entry) -> Result<(), String> {
    if e.kind == EntryKind::Directory {
        // never into a folder that is not really in this one
        if e.parent as u64 != dir {
            return Err(bad(format!("folder in block {}", e.lba)));
        }
        for c in m.volume().read_dir(e.lba).map_err(bad)? {
            remove_entry(m, e.lba, &c)?;
        }
    }
    m.delete(dir, &e.name).map_err(change_error)?;
    Ok(())
}

pub fn local<T>(img: &Path, write: bool, f: impl FnOnce(&Hdf) -> Result<T, String>) -> Result<T, String> {
    let _g = image_lock();
    if write {
        *kept() = None;
    }
    f(&Hdf::open(img, write)?)
}

// ── reading many files ──

/// Folders remembered of an open image.
const FOLDERS: usize = 64;
/// An image not read for this long is closed.
const IDLE: Duration = Duration::from_secs(2);

/// A partition opened for reading, with the folders already looked into.
struct OpenPart {
    fs: Fs,
    /// Path in the partition → its entries by name, both in lower case.
    folders: HashMap<String, HashMap<String, Node>>,
}

/// The image files were last read from. Opening it takes longer than reading a
/// small file, and a hard disk can have hundreds of thousands of those.
struct Kept {
    img: PathBuf,
    stamp: (u64, SystemTime),
    hdf: Hdf,
    parts: HashMap<String, OpenPart>,
    used: Instant,
}

/// Only used while `image_lock` is held.
static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

fn kept() -> MutexGuard<'static, Option<Kept>> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

impl OpenPart {
    fn find(&mut self, path: &[&str]) -> Result<Node, String> {
        let Some((name, dirs)) = path.split_last().filter(|_| matches!(self.fs, Fs::Other(_))) else {
            return self.fs.find(path); // FFS finds a name without reading the whole folder
        };
        let key = dirs.join("/").to_lowercase();
        if !self.folders.contains_key(&key) {
            let dir = self.find(dirs)?;
            if !dir.entry.dir {
                return Err(not_found(&path.join("/")));
            }
            let mut names = HashMap::new();
            for n in self.fs.children(&dir)? {
                names.entry(n.entry.name.to_lowercase()).or_insert(n);
            }
            if self.folders.len() >= FOLDERS {
                self.folders.clear();
            }
            self.folders.insert(key.clone(), names);
        }
        let names = &self.folders[&key];
        names.get(&name.to_lowercase()).or_else(|| names.get(&host_text(name).to_lowercase())).cloned().ok_or_else(|| not_found(&path.join("/")))
    }
}

/// The contents and the date of a file. The image stays open for the next one,
/// until it is changed or not read for a while.
pub fn read_file(img: &Path, path: &str) -> Result<(Vec<u8>, Option<i64>), String> {
    let _g = image_lock();
    let stamp = std::fs::metadata(img).and_then(|m| Ok((m.len(), m.modified()?))).map_err(|e| format!("{}: {e}", img.display()))?;
    let mut slot = kept();
    if !slot.as_ref().is_some_and(|k| k.img == img && k.stamp == stamp) {
        if slot.is_none() {
            std::thread::spawn(close_when_idle);
        }
        *slot = Some(Kept { img: img.into(), stamp, hdf: Hdf::open(img, false)?, parts: HashMap::new(), used: Instant::now() });
    }
    let k = slot.as_mut().unwrap();
    k.used = Instant::now();
    let (part, rest) = k.hdf.place(path)?.ok_or_else(|| not_found(path))?;
    if !k.parts.contains_key(&part.name) {
        k.parts.insert(part.name.clone(), OpenPart { fs: k.hdf.fs(part)?, folders: HashMap::new() });
    }
    let p = k.parts.get_mut(&part.name).unwrap();
    let n = p.find(&rest)?;
    Ok((p.fs.read(&n)?, n.entry.mtime))
}

/// So that the disk an image is on can be ejected.
fn close_when_idle() {
    loop {
        std::thread::sleep(IDLE / 2);
        let _g = image_lock();
        let mut slot = kept();
        if slot.as_ref().is_none_or(|k| k.used.elapsed() >= IDLE) {
            *slot = None;
            return;
        }
    }
}

/// A new, empty image of `mb` megabytes: a partition table with one bootable FFS partition, DH0.
pub fn create(path: &str, name: &str, mb: u32) -> Result<(), String> {
    let name = amiga_name_max(name.trim(), 30)?;
    if !(4..=2000).contains(&mb) {
        return Err(tr("A méret 4 és 2000 MB között lehet.", "The size can be 4 to 2000 MB."));
    }
    let err = |e: io::Error| format!("{path}: {e}");
    let file = File::options().read(true).write(true).create_new(true).open(path).map_err(err)?;
    let r = (|| {
        let size = mb as u64 * 1024 * 1024;
        file.set_len(size).map_err(err)?;
        // 16 heads × 63 sectors; the table is in the first two cylinders
        let geometry = amiga_rdb::Geometry { cylinders: (size / 512 / (16 * 63)) as u32, heads: 16, sectors: 63, block_size: 512 };
        let part = amiga_rdb::PartitionSpec::by_cylinders(2, geometry.cylinders - 1).named("DH0").bootable(0);
        let mut disk = Disk(Dev::new(Img::raw(file.try_clone().map_err(err)?, size), 0, size / 512, 512), false);
        amiga_rdb::RdbBuilder::new(geometry).partition(part).build(&mut disk).map_err(bad)?;
        let h = Hdf::open(Path::new(path), true)?;
        let p = h.parts.first().ok_or("no partition")?;
        let blocks = p.len / 512;
        let mut dev = Dev::new(h.dup()?, p.start, blocks, 512);
        let opts = amiga_ffs::FormatOptions::new(Variant::FfsIntl, blocks, &name).created(date(now()));
        amiga_ffs::format(&mut dev, &opts).map_err(bad)?;
        Ok(())
    })();
    if r.is_err() {
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn data(n: usize) -> Vec<u8> {
        (0..n as u32).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("filestar-hdf-{}-{name}.hdf", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    /// The crate's own check of the whole volume.
    fn clean(h: &Hdf) {
        let r = h.volume(&h.parts[0]).unwrap().validate();
        assert!(r.is_clean(), "{r:?}");
    }

    fn exercise(h: &Hdf, root: &str) {
        let at = |s: &str| format!("{root}{s}");
        let free = h.info(root).unwrap().free;
        h.mkdir(&at("Devs/Keymaps")).unwrap();
        h.mkdir(&at("devs")).unwrap();
        for n in [0, 1, 512, 36_864, 36_865, 3_000_000] {
            h.write_file(&at(&format!("Devs/f{n}")), &data(n), Some(1_700_000_000)).unwrap();
        }
        assert_eq!(h.read_file(&at("DEVS/F3000000")).unwrap(), (data(3_000_000), Some(1_700_000_000)));
        // replaced by a longer and a shorter one
        for n in [100_000, 10] {
            h.write_file(&at("Devs/f512"), &data(n), None).unwrap();
            assert_eq!(h.read_file(&at("Devs/f512")).unwrap().0, data(n));
        }
        // too large: refused, and the old one stays
        assert!(h.write_file(&at("Devs/f512"), &data(30_000_000), None).is_err());
        assert_eq!(h.read_file(&at("Devs/f512")).unwrap().0, data(10));
        assert!(h.rename(&at("Devs"), &at("Devs/Keymaps/x"), false).is_err());
        assert!(h.rename(&at("Devs/f1"), &at("Devs/f0"), false).is_err());
        assert!(h.rename(&at("Devs/f1"), &at("Devs/Keymaps/ONE"), false).unwrap());
        assert!(h.rename(&at("Devs/Keymaps/one"), &at("Devs/f0"), true).unwrap());
        assert_eq!(h.read_file(&at("Devs/f0")).unwrap().0, data(1));
        assert!(h.write_file(&at("no/such"), b"", None).is_err());
        assert!(h.write_file(&at(&"x".repeat(31)), b"", None).is_err());
        assert_eq!(h.walk(root).unwrap().len(), 7);
        clean(h);
        h.remove(&at("Devs")).unwrap();
        clean(h);
        assert_eq!(h.info(root).unwrap().free, free);
        assert!(h.list(root).unwrap().is_empty());
    }

    #[test]
    fn partitioned_image() {
        let p = temp("rdb");
        create(&p.display().to_string(), "System", 20).unwrap();
        assert!(create(&p.display().to_string(), "System", 20).is_err());
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 20 << 20);
        let h = Hdf::open(&p, true).unwrap();
        let l = h.list("").unwrap();
        assert_eq!((l.len(), l[0].name.as_str(), l[0].dir), (1, "DH0", true));
        assert_eq!((h.info("dh0").unwrap().name.as_str(), h.info("DH0/x").unwrap().read_only), ("System", false));
        exercise(&h, "DH0/");
        // the partition list itself is not changed
        assert!(h.mkdir("DH0").is_ok() && h.mkdir("DH1").is_err() && h.remove("DH0").is_err());
        assert!(h.write_file("x", b"", None).is_err() && h.rename("DH0", "DH1", false).is_err());
        assert_eq!(h.walk("").unwrap().len(), 1);
        drop(h);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn virtual_disks() {
        for dynamic in [false, true] {
            let p = temp(if dynamic { "dyn" } else { "fix" });
            create(&p.display().to_string(), "System", 20).unwrap();
            let raw = std::fs::read(&p).unwrap();
            std::fs::write(&p, crate::vhd::make(&raw, dynamic)).unwrap();
            let h = Hdf::open(&p, true).unwrap();
            assert_eq!(h.size, 20 << 20);
            exercise(&h, "DH0/");
            drop(h);
            let _ = std::fs::remove_file(&p);
        }
    }

    #[test]
    fn hardfile_without_a_table() {
        for (variant, name) in [(Variant::Ofs, "ofs"), (Variant::FfsIntl, "ffs"), (Variant::FfsIntlDircache, "dc")] {
            let p = temp(name);
            let blocks = 20 * 2048u64;
            // 7 blocks more than whole "cylinders"
            let f = File::options().read(true).write(true).create_new(true).open(&p).unwrap();
            f.set_len((blocks + 7) * 512).unwrap();
            amiga_ffs::format(&mut Dev::new(Img::raw(f, blocks * 512), 0, blocks, 512), &amiga_ffs::FormatOptions::new(variant, blocks, b"Hard")).unwrap();
            let h = Hdf::open(&p, true).unwrap();
            assert_eq!(h.info("").unwrap().name, "Hard");
            exercise(&h, "");
            drop(h);
            let _ = std::fs::remove_file(&p);
        }
    }

    #[test]
    fn long_names() {
        let p = temp("long");
        let f = File::options().read(true).write(true).create_new(true).open(&p).unwrap();
        f.set_len(4 << 20).unwrap();
        amiga_ffs::format(&mut Dev::new(Img::raw(f, 4 << 20), 0, 8192, 512), &amiga_ffs::FormatOptions::new(Variant::FfsIntlLongname, 8192, b"L")).unwrap();
        let h = Hdf::open(&p, true).unwrap();
        let n = "x".repeat(100);
        h.write_file(&n, b"1", None).unwrap();
        assert_eq!(h.list("").unwrap()[0].name, n);
        clean(&h);
        drop(h);
        let _ = std::fs::remove_file(&p);
    }

    /// PFS3 and SFS volumes made by the crate that reads them: found, listed, read, not written.
    #[test]
    fn pfs3_and_sfs_are_read_only() {
        use disk_core::filesystem::{CreateDirectoryOptions, CreateFileOptions, EditableFilesystem};
        fn fill(fs: &mut dyn EditableFilesystem) {
            let root = fs.root().unwrap();
            let d = fs.create_directory(&root, "Prefs", &CreateDirectoryOptions::default()).unwrap();
            fs.create_file(&d, "Big", &mut &data(200_000)[..], 200_000, &CreateFileOptions::default()).unwrap();
            fs.sync_metadata().unwrap();
        }
        for pfs in [true, false] {
            let p = temp(if pfs { "pfs" } else { "sfs" });
            let blank = if pfs { fs_amiga::pfs3::create_blank_pfs3(40960, "Work") } else { fs_amiga::sfs::create_blank_sfs(40960, "Work") };
            std::fs::write(&p, blank.unwrap()).unwrap();
            let f = File::options().read(true).write(true).open(&p).unwrap();
            if pfs { fill(&mut Pfs3Filesystem::open(f, 0).unwrap()) } else { fill(&mut SfsFilesystem::open(f, 0).unwrap()) }
            let h = Hdf::open(&p, true).unwrap();
            assert_eq!(h.read_file("prefs/BIG").unwrap().0, data(200_000));
            assert_eq!(h.walk("").unwrap().len(), 2);
            let i = h.info("").unwrap();
            assert!(i.read_only && i.total == 40960 && i.free < i.total, "{i:?}");
            assert!(h.write_file("x", b"", None).is_err() && h.remove("Prefs").is_err());
            drop(h);
            let _ = std::fs::remove_file(&p);
        }
    }

    /// The image kept open must not hide a change.
    #[test]
    fn reads_after_changes() {
        let img = temp("kept");
        create(&img.display().to_string(), "Kept", 8).unwrap();
        for i in 0..3u8 {
            local(&img, true, |h| h.write_file("DH0/a", &[i; 700], None)).unwrap();
            assert_eq!(read_file(&img, "dh0/A").unwrap().0, [i; 700]);
            assert_eq!(read_file(&img, "DH0/a").unwrap().0, [i; 700]);
        }
        local(&img, true, |h| h.remove("DH0/a")).unwrap();
        assert!(read_file(&img, "DH0/a").is_err());
        assert!(read_file(&img, "DH1/a").is_err());
        let _ = std::fs::remove_file(&img);
    }

    #[test]
    fn refuses_other_files() {
        let p = temp("bad");
        for b in [vec![], vec![0u8; 100_000], b"RS-IDE\x1a\0".to_vec(), b"RDSK".repeat(2000), b"DOS\x01".repeat(3000)] {
            std::fs::write(&p, &b).unwrap();
            assert!(Hdf::open(&p, false).and_then(|h| h.list("")).is_err());
        }
        // a damaged list of file systems does not hide the partitions
        std::fs::remove_file(&p).unwrap();
        create(&p.display().to_string(), "S", 8).unwrap();
        let mut b = std::fs::read(&p).unwrap();
        b[32..36].fill(0);
        amiga_rdb::seal_checksum(&mut b[..512], 64).unwrap();
        std::fs::write(&p, &b).unwrap();
        assert!(Hdf::open(&p, false).unwrap().list("DH0").is_ok());
        // a table whose partition is cut off is read-only
        std::fs::remove_file(&p).unwrap();
        create(&p.display().to_string(), "S", 20).unwrap();
        File::options().write(true).open(&p).unwrap().set_len(15 << 20).unwrap();
        let h = Hdf::open(&p, true).unwrap();
        assert!(h.list("DH0").is_ok() && h.write_file("DH0/x", b"1", None).is_err());
        drop(h);
        let _ = std::fs::remove_file(&p);
    }
}
