//! Amiga disk images (.adf), read and written directly, without an outside
//! tool: 880 KB (DD) and 1.76 MB (HD) floppies with the AmigaDOS file system,
//! OFS or FFS, with or without the international mode.
//!
//! The image is a flat file of 512-byte blocks of big-endian longs. The root
//! block is in the middle; it and every folder hold a hash table of 72 chains
//! of file / folder headers. A file header lists the data blocks (72 of them,
//! the rest in extension blocks). A bitmap block marks the free blocks.
//!
//! As with the Commodore images, every operation reads the whole image, changes
//! it in memory and writes it back only when everything succeeded.
//!
//! Disks with a directory cache (DOS\4, DOS\5) are read-only here: the cache
//! would have to be kept up to date. File names on the host: Latin-1 becomes
//! Unicode; characters a host file name cannot have are written as `{xx}` (hex).

use crate::cbm::{image_lock, save_image};
use crate::conn::WalkItem;
use crate::settings::tr;
use crate::xfer::{sort_entries, Entry};
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;

const BS: usize = 512;
/// Entries of a hash table, and data block pointers of a header.
const SLOTS: usize = 72;
const MAX_NAME: usize = 30;

// block types (first long) and secondary types (last long)
const T_HEADER: u32 = 2;
const T_DATA: u32 = 8;
const T_LIST: u32 = 16;
const ST_ROOT: i32 = 1;
const ST_DIR: i32 = 2;
const ST_SOFTLINK: i32 = 3;
const ST_FILE: i32 = -3;
const ST_LINKFILE: i32 = -4;

// byte offsets in root / header blocks
const OWN_KEY: usize = 4;
const HIGH_SEQ: usize = 8;
const FIRST_DATA: usize = 16;
const CHECKSUM: usize = 20;
const TABLE: usize = 24;
const BM_FLAG: usize = 312;
const BM_PAGE: usize = 316;
const PROTECT: usize = 320;
const BYTE_SIZE: usize = 324;
const COMMENT: usize = 328;
const DATE: usize = 420;
const NAME: usize = 432;
const REAL_ENTRY: usize = 468;
const NEXT_LINK: usize = 472;
const DISK_DATE: usize = 472;
const CREATE_DATE: usize = 484;
const HASH_CHAIN: usize = 496;
const PARENT: usize = 500;
const EXTENSION: usize = 504;
const SEC_TYPE: usize = 508;

/// 1978-01-01, the Amiga's day 0, in Unix seconds.
pub(crate) const EPOCH: i64 = 252_460_800;

pub struct Volume {
    data: Vec<u8>,
    /// Blocks of the file system (80 cylinders; a longer image keeps its extra tracks untouched).
    blocks: u32,
    root: u32,
    /// The 4th byte of the boot block: bit 0 FFS, bit 1 international, bit 2 directory cache.
    flags: u8,
}

/// What the pane's footer shows, for a floppy (.adf) or a partition of a hard disk (.hdf).
#[derive(Serialize, Clone, Debug)]
pub struct Info {
    pub kind: String,
    pub name: String,
    /// "OFS", "FFS", "FFS Intl", "OFS DirCache"…
    pub fs: String,
    pub free: u32,
    pub total: u32,
    /// Data bytes of a block (488 or 512)
    pub block: u32,
    pub read_only: bool,
}

/// One entry of a folder.
#[derive(Clone)]
struct Item {
    block: u32,
    name: Vec<u8>,
    sec: i32,
}

impl Item {
    fn is_dir(&self) -> bool {
        self.sec == ST_DIR
    }
}

fn damaged(what: impl std::fmt::Display) -> String {
    tr(&format!("Sérült Amiga lemezkép: {what}"), &format!("Damaged Amiga disk image: {what}"))
}

fn not_found(path: &str) -> String {
    format!("not found: {path}")
}

impl Volume {
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, String> {
        // 80 cylinders of 2 × 11 (DD) or 2 × 22 (HD) blocks; some images have up to 84
        let cyl = [11264usize, 22528].into_iter().find(|c| data.len() % c == 0 && (80..=84).contains(&(data.len() / c)));
        let Some(cyl) = cyl else {
            return Err(tr(
                &format!("Ez nem 880 KB-os (DD) vagy 1,76 MB-os (HD) ADF lemezkép ({} bájt).", data.len()),
                &format!("Not an 880 KB (DD) or 1.76 MB (HD) ADF image ({} bytes).", data.len()),
            ));
        };
        let blocks = (cyl * 80 / BS) as u32;
        let v = Self { flags: data[3], data, blocks, root: blocks / 2 };
        let root_ok = v.long(v.root, 0) == T_HEADER && v.sec(v.root) == ST_ROOT;
        if &v.data[..3] != b"DOS" || v.flags > 7 || !root_ok {
            return Err(tr(
                "Ezen a lemezen nincs AmigaDOS fájlrendszer (pl. saját betöltős játék vagy demó), ezért nem lehet megnyitni.",
                "This disk has no AmigaDOS file system (e.g. a game or demo with its own loader), so it cannot be opened.",
            ));
        }
        if v.flags > 5 || v.long(v.root, 12) != SLOTS as u32 {
            return Err(tr("Ezt az AmigaDOS fájlrendszert (hosszú fájlnevek) a FileStar nem ismeri.", "FileStar does not know this AmigaDOS file system (long file names)."));
        }
        Ok(v)
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.data
    }

    fn ffs(&self) -> bool {
        self.flags & 1 != 0
    }
    fn intl(&self) -> bool {
        self.flags & 6 != 0
    }
    /// Data bytes in a block: OFS blocks have a 24-byte header.
    fn payload(&self) -> usize {
        if self.ffs() { BS } else { BS - 24 }
    }

    // ── blocks ──

    /// A block number read from the disk that may be followed.
    fn check(&self, b: u32) -> Result<u32, String> {
        if b >= 2 && b < self.blocks { Ok(b) } else { Err(damaged(format!("block {b}"))) }
    }

    fn block(&self, b: u32) -> &[u8] {
        &self.data[b as usize * BS..(b as usize + 1) * BS]
    }

    fn block_mut(&mut self, b: u32) -> &mut [u8] {
        &mut self.data[b as usize * BS..(b as usize + 1) * BS]
    }

    fn long(&self, b: u32, off: usize) -> u32 {
        let o = b as usize * BS + off;
        u32::from_be_bytes(self.data[o..o + 4].try_into().unwrap())
    }

    fn put(&mut self, b: u32, off: usize, v: u32) {
        let o = b as usize * BS + off;
        self.data[o..o + 4].copy_from_slice(&v.to_be_bytes());
    }

    fn sec(&self, b: u32) -> i32 {
        self.long(b, SEC_TYPE) as i32
    }

    /// The sum of all longs; 0 in a block with a good checksum.
    fn sum(&self, b: u32) -> u32 {
        (0..BS / 4).fold(0u32, |s, i| s.wrapping_add(self.long(b, i * 4)))
    }

    /// Sets the checksum of a block (kept at `off`: 20, or 0 in the bitmap).
    fn seal(&mut self, b: u32, off: usize) {
        self.put(b, off, 0);
        let s = self.sum(b);
        self.put(b, off, s.wrapping_neg());
    }

    fn put_date(&mut self, b: u32, off: usize, unix: i64) {
        let (d, m, t) = amiga_date(unix);
        self.put(b, off, d);
        self.put(b, off + 4, m);
        self.put(b, off + 8, t);
    }

    fn date(&self, b: u32) -> Option<i64> {
        unix_date(self.long(b, DATE), self.long(b, DATE + 4), self.long(b, DATE + 8))
    }

    fn name_of(&self, b: u32) -> Vec<u8> {
        let s = self.block(b);
        s[NAME + 1..NAME + 1 + (s[NAME] as usize).min(MAX_NAME)].to_vec()
    }

    // ── bitmap ──

    /// The bitmap block, when it can be trusted.
    fn bitmap(&self) -> Option<u32> {
        let b = self.check(self.long(self.root, BM_PAGE)).ok()?;
        (self.long(self.root, BM_FLAG) == u32::MAX && self.sum(b) == 0).then_some(b)
    }

    fn is_free(&self, bm: u32, b: u32) -> bool {
        let i = b as usize - 2;
        self.long(bm, 4 + i / 32 * 4) & (1 << (i % 32)) != 0
    }

    fn set_free(&mut self, bm: u32, b: u32, free: bool) {
        let i = b as usize - 2;
        let off = 4 + i / 32 * 4;
        let v = self.long(bm, off);
        self.put(bm, off, if free { v | 1 << (i % 32) } else { v & !(1 << (i % 32)) });
    }

    pub fn free_blocks(&self) -> u32 {
        self.bitmap().map_or(0, |bm| (2..self.blocks).filter(|b| self.is_free(bm, *b)).count() as u32)
    }

    /// The bitmap block, or why the disk cannot be written.
    fn writable(&self) -> Result<u32, String> {
        if self.flags & 4 != 0 {
            return Err(tr(
                "A könyvtár-gyorsítótáras (DirCache) Amiga lemezek itt csak olvashatók.",
                "Amiga disks with a directory cache (DirCache) are read-only here.",
            ));
        }
        self.bitmap().ok_or_else(|| {
            tr(
                "A lemez foglaltsági térképe érvénytelen, ezért a FileStar nem ír rá. Tedd be az Amigába (vagy emulátorba) írhatóan: az AmigaDOS kijavítja.",
                "The disk's block bitmap is not valid, so FileStar does not write to it. Insert it write-enabled in the Amiga (or an emulator): AmigaDOS repairs it.",
            )
        })
    }

    /// `n` free blocks, marked as used: from the root block up, then from the start.
    fn alloc(&mut self, bm: u32, n: usize) -> Result<Vec<u32>, String> {
        let v: Vec<u32> = (self.root..self.blocks).chain(2..self.root).filter(|b| self.is_free(bm, *b)).take(n).collect();
        if v.len() < n {
            return Err(tr(
                &format!("Nincs elég hely a lemezen: {n} blokk kell, {} szabad.", v.len()),
                &format!("Not enough room on the disk: {n} blocks needed, {} free.", v.len()),
            ));
        }
        for b in &v {
            self.set_free(bm, *b, false);
        }
        self.seal(bm, 0);
        Ok(v)
    }

    fn release(&mut self, bm: u32, blocks: &[u32]) {
        for b in blocks {
            self.set_free(bm, *b, true);
        }
        self.seal(bm, 0);
    }

    // ── folders ──

    fn upper(&self, c: u8) -> u8 {
        match c {
            b'a'..=b'z' => c - 32,
            0xE0..=0xFE if self.intl() && c != 0xF7 => c - 32,
            _ => c,
        }
    }

    fn same(&self, a: &[u8], b: &[u8]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| self.upper(*x) == self.upper(*y))
    }

    /// The offset of a name's chain in the hash table.
    fn slot(&self, name: &[u8]) -> usize {
        let h = name.iter().fold(name.len() as u32, |h, c| (h * 13 + self.upper(*c) as u32) & 0x7FF);
        TABLE + (h as usize % SLOTS) * 4
    }

    fn items(&self, dir: u32) -> Result<Vec<Item>, String> {
        let mut out = vec![];
        let mut seen = HashSet::new();
        for i in 0..SLOTS {
            let mut b = self.long(dir, TABLE + i * 4);
            while b != 0 {
                self.check(b)?;
                if !seen.insert(b) || self.long(b, 0) != T_HEADER {
                    return Err(damaged(format!("directory entry in block {b}")));
                }
                let it = Item { block: b, name: self.name_of(b), sec: self.sec(b) };
                // a folder below itself would make every walk endless
                if it.is_dir() && self.long(b, PARENT) != dir {
                    return Err(damaged(format!("folder in block {b}")));
                }
                out.push(it);
                b = self.long(b, HASH_CHAIN);
            }
        }
        Ok(out)
    }

    fn lookup(&self, dir: u32, name: &[u8]) -> Result<Option<Item>, String> {
        Ok(self.items(dir)?.into_iter().find(|i| self.same(&i.name, name)))
    }

    /// The entry at a path; None for the root ("").
    fn find(&self, path: &str) -> Result<Option<Item>, String> {
        let mut dir = self.root;
        let mut cur: Option<Item> = None;
        for part in parts(path) {
            if cur.as_ref().is_some_and(|c| !c.is_dir()) {
                return Err(not_found(path));
            }
            let it = self.lookup(dir, &amiga_name(part)?)?.ok_or_else(|| not_found(path))?;
            dir = it.block;
            cur = Some(it);
        }
        Ok(cur)
    }

    fn find_dir(&self, path: &str) -> Result<u32, String> {
        match self.find(path)? {
            None => Ok(self.root),
            Some(i) if i.is_dir() => Ok(i.block),
            Some(_) => Err(tr(&format!("Nem mappa: {path}"), &format!("Not a folder: {path}"))),
        }
    }

    fn entry(&self, it: &Item) -> Entry {
        // a hard link to a file has the size of that file
        let src = if it.sec == ST_LINKFILE { self.check(self.long(it.block, REAL_ENTRY)).unwrap_or(it.block) } else { it.block };
        let file = matches!(it.sec, ST_FILE | ST_LINKFILE);
        Entry {
            name: host_name(&it.name),
            dir: it.is_dir(),
            size: if file { self.long(src, BYTE_SIZE) as u64 } else { 0 },
            mtime: self.date(it.block),
            perms: Some(protection(self.long(it.block, PROTECT))),
            link: !file && !it.is_dir() || it.sec == ST_LINKFILE,
        }
    }

    pub fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        let mut v: Vec<Entry> = self.items(self.find_dir(path)?)?.iter().map(|i| self.entry(i)).collect();
        sort_entries(&mut v);
        Ok(v)
    }

    /// (folder?, size, date) of an entry, None when there is no such entry.
    pub fn stat(&self, path: &str) -> Option<(bool, u64, Option<i64>)> {
        match self.find(path).ok()? {
            None => Some((true, 0, None)),
            Some(i) => {
                let e = self.entry(&i);
                Some((e.dir, e.size, e.mtime))
            }
        }
    }

    /// Everything under a folder, folders before their contents.
    pub fn walk(&self, path: &str) -> Result<Vec<WalkItem>, String> {
        let mut out = vec![];
        let mut stack = vec![(self.find_dir(path)?, String::new())];
        while let Some((dir, pre)) = stack.pop() {
            for i in self.items(dir)? {
                let e = self.entry(&i);
                let rel = format!("{pre}{}", e.name);
                if e.dir {
                    stack.push((i.block, format!("{rel}/")));
                }
                out.push(WalkItem { rel, dir: e.dir, size: e.size, mtime: e.mtime });
            }
        }
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(out)
    }

    pub fn info(&self) -> Info {
        let fs = format!("{}{}", if self.ffs() { "FFS" } else { "OFS" }, match self.flags >> 1 { 0 => "", 1 => " Intl", _ => " DirCache" });
        Info {
            kind: "adf".into(),
            name: self.name_of(self.root).iter().map(|b| *b as char).collect(),
            fs,
            free: self.free_blocks(),
            total: self.blocks - 2,
            block: self.payload() as u32,
            read_only: self.writable().is_err(),
        }
    }

    // ── files ──

    /// The data blocks of a file, and its extension blocks.
    fn file_blocks(&self, header: u32) -> Result<(Vec<u32>, Vec<u32>), String> {
        let (mut data, mut ext) = (vec![], vec![]);
        let want = (self.long(header, BYTE_SIZE) as usize).div_ceil(self.payload());
        let mut b = header;
        loop {
            for i in 0..(self.long(b, HIGH_SEQ) as usize).min(SLOTS) {
                data.push(self.check(self.long(b, TABLE + (SLOTS - 1 - i) * 4))?);
            }
            b = self.long(b, EXTENSION);
            if b == 0 {
                break;
            }
            self.check(b)?;
            if ext.contains(&b) || self.long(b, 0) != T_LIST {
                return Err(damaged(format!("file extension block {b}")));
            }
            ext.push(b);
        }
        if data.len() < want {
            return Err(damaged(format!("file header in block {header}")));
        }
        Ok((data, ext))
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, String> {
        let it = self.find(path)?.ok_or_else(|| not_found(path))?;
        let header = match it.sec {
            ST_FILE => it.block,
            ST_LINKFILE => {
                let r = self.check(self.long(it.block, REAL_ENTRY))?;
                if self.sec(r) != ST_FILE {
                    return Err(damaged(format!("link in block {}", it.block)));
                }
                r
            }
            ST_DIR => return Err(tr(&format!("Ez egy mappa: {path}"), &format!("This is a folder: {path}"))),
            _ => return Err(tr(&format!("Hivatkozás, nem másolható: {path}"), &format!("A link, it cannot be copied: {path}"))),
        };
        let size = self.long(header, BYTE_SIZE) as usize;
        let mut out = Vec::new();
        for b in self.file_blocks(header)?.0 {
            let n = (size - out.len()).min(self.payload());
            if self.ffs() {
                out.extend_from_slice(&self.block(b)[..n]);
            } else {
                if self.long(b, 0) != T_DATA {
                    return Err(damaged(format!("data block {b}")));
                }
                out.extend_from_slice(&self.block(b)[24..24 + n]);
            }
        }
        Ok(out)
    }

    // ── changes ──

    /// Marks a folder (and the disk) as changed now.
    fn touch(&mut self, dir: u32) {
        let now = now();
        self.put_date(dir, DATE, now);
        self.seal(dir, CHECKSUM);
        self.put_date(self.root, DISK_DATE, now);
        self.seal(self.root, CHECKSUM);
    }

    /// Adds a header block to a folder: at the end of its name's chain.
    fn link(&mut self, dir: u32, b: u32) {
        let mut at = (dir, self.slot(&self.name_of(b)));
        while self.long(at.0, at.1) != 0 {
            at = (self.long(at.0, at.1), HASH_CHAIN);
        }
        self.put(b, HASH_CHAIN, 0);
        self.put(b, PARENT, dir);
        self.seal(b, CHECKSUM);
        self.put(at.0, at.1, b);
        self.seal(at.0, CHECKSUM);
        self.touch(dir);
    }

    fn unlink(&mut self, b: u32) -> Result<(), String> {
        let dir = self.check(self.long(b, PARENT))?;
        // `items` has checked the chains; the entry is found by its block, not by its hash
        self.items(dir)?;
        for i in 0..SLOTS {
            let mut at = (dir, TABLE + i * 4);
            while self.long(at.0, at.1) != 0 {
                let cur = self.long(at.0, at.1);
                if cur == b {
                    self.put(at.0, at.1, self.long(b, HASH_CHAIN));
                    self.seal(at.0, CHECKSUM);
                    self.touch(dir);
                    return Ok(());
                }
                at = (cur, HASH_CHAIN);
            }
        }
        Err(damaged(format!("directory entry in block {b}")))
    }

    fn remove_item(&mut self, bm: u32, it: &Item) -> Result<(), String> {
        let mut blocks = vec![it.block];
        match it.sec {
            ST_DIR => {
                for i in self.items(it.block)? {
                    self.remove_item(bm, &i)?;
                }
            }
            ST_FILE => {
                let (d, e) = self.file_blocks(it.block)?;
                blocks.extend(d);
                blocks.extend(e);
            }
            ST_SOFTLINK => {}
            _ => return Err(linked(it)),
        }
        if it.sec != ST_SOFTLINK && self.long(it.block, NEXT_LINK) != 0 {
            return Err(linked(it));
        }
        self.unlink(it.block)?;
        self.release(bm, &blocks);
        Ok(())
    }

    /// Deletes a file, or a folder with everything in it.
    pub fn remove(&mut self, path: &str) -> Result<(), String> {
        let bm = self.writable()?;
        let it = self.find(path)?.ok_or_else(|| not_found(path))?;
        self.remove_item(bm, &it)
    }

    /// A header block for a new file or folder (not yet in its folder).
    fn header(&mut self, b: u32, name: &[u8], sec: i32, mtime: i64) {
        self.block_mut(b).fill(0);
        self.put(b, 0, T_HEADER);
        self.put(b, OWN_KEY, b);
        self.put_name(b, name);
        self.put_date(b, DATE, mtime);
        self.put(b, SEC_TYPE, sec as u32);
    }

    fn put_name(&mut self, b: u32, name: &[u8]) {
        let s = self.block_mut(b);
        s[NAME..NAME + 1 + MAX_NAME].fill(0);
        s[NAME] = name.len() as u8;
        s[NAME + 1..NAME + 1 + name.len()].copy_from_slice(name);
    }

    /// Makes a folder, with the missing ones above it; an existing one is fine.
    pub fn mkdir(&mut self, path: &str) -> Result<(), String> {
        let bm = self.writable()?;
        let mut dir = self.root;
        for part in parts(path) {
            let name = amiga_name(part)?;
            dir = match self.lookup(dir, &name)? {
                Some(i) if i.is_dir() => i.block,
                Some(_) => return Err(exists(path)),
                None => {
                    let b = self.alloc(bm, 1)?[0];
                    self.header(b, &name, ST_DIR, now());
                    self.link(dir, b);
                    b
                }
            };
        }
        Ok(())
    }

    /// Writes a file; an existing one is replaced and keeps its protection bits and comment.
    pub fn write_file(&mut self, path: &str, bytes: &[u8], mtime: Option<i64>) -> Result<(), String> {
        let bm = self.writable()?;
        let (parent, base) = split_path(path);
        let name = amiga_name(base)?;
        let dir = self.find_dir(parent)?;
        let mut keep = None;
        if let Some(old) = self.lookup(dir, &name)? {
            if old.sec != ST_FILE {
                return Err(exists(path));
            }
            let comment = self.block(old.block)[COMMENT..COMMENT + 80].to_vec();
            // the archived bit goes: the file has changed
            keep = Some((self.long(old.block, PROTECT) & !0x10, comment));
            self.remove_item(bm, &old)?;
        }
        let pay = self.payload();
        let nd = bytes.len().div_ceil(pay);
        let ne = nd.div_ceil(SLOTS).saturating_sub(1);
        // the header, then each extension block before the data blocks it lists
        let all = self.alloc(bm, 1 + nd + ne)?;
        let mut lists = vec![];
        let mut data = vec![];
        for (i, b) in all.into_iter().enumerate() {
            if i % (SLOTS + 1) == 0 { lists.push(b) } else { data.push(b) }
        }
        let head = lists[0];
        self.header(head, &name, ST_FILE, mtime.filter(|t| *t >= EPOCH).unwrap_or_else(now));
        self.put(head, BYTE_SIZE, bytes.len() as u32);
        self.put(head, FIRST_DATA, data.first().copied().unwrap_or(0));
        if let Some((protect, comment)) = keep {
            self.put(head, PROTECT, protect);
            self.block_mut(head)[COMMENT..COMMENT + 80].copy_from_slice(&comment);
        }
        for (i, &b) in lists.iter().enumerate() {
            if i > 0 {
                self.block_mut(b).fill(0);
                self.put(b, 0, T_LIST);
                self.put(b, OWN_KEY, b);
                self.put(b, PARENT, head);
                self.put(b, SEC_TYPE, ST_FILE as u32);
            }
            let part = &data[i * SLOTS..((i + 1) * SLOTS).min(data.len())];
            self.put(b, HIGH_SEQ, part.len() as u32);
            for (k, &d) in part.iter().enumerate() {
                self.put(b, TABLE + (SLOTS - 1 - k) * 4, d);
            }
            self.put(b, EXTENSION, lists.get(i + 1).copied().unwrap_or(0));
            self.seal(b, CHECKSUM);
        }
        for (i, part) in bytes.chunks(pay).enumerate() {
            let b = data[i];
            self.block_mut(b).fill(0);
            if self.ffs() {
                self.block_mut(b)[..part.len()].copy_from_slice(part);
            } else {
                self.put(b, 0, T_DATA);
                self.put(b, 4, head);
                self.put(b, 8, i as u32 + 1);
                self.put(b, 12, part.len() as u32);
                self.put(b, 16, data.get(i + 1).copied().unwrap_or(0));
                self.block_mut(b)[24..24 + part.len()].copy_from_slice(part);
                self.seal(b, CHECKSUM);
            }
        }
        self.link(dir, head);
        Ok(())
    }

    /// Renames or moves a file or folder. `replace`: a file already there is overwritten.
    pub fn rename(&mut self, from: &str, to: &str, replace: bool) -> Result<(), String> {
        let bm = self.writable()?;
        let it = self.find(from)?.ok_or_else(|| not_found(from))?;
        let (parent, base) = split_path(to);
        let name = amiga_name(base)?;
        let dir = self.find_dir(parent)?;
        // a folder cannot go into itself
        let mut up = dir;
        while up != self.root {
            if up == it.block {
                return Err(tr("Egy mappa nem másolható önmagába", "A folder cannot be copied into itself"));
            }
            up = self.check(self.long(up, PARENT))?;
        }
        if let Some(old) = self.lookup(dir, &name)?.filter(|o| o.block != it.block) {
            if !replace || old.is_dir() || it.is_dir() {
                return Err(exists(to));
            }
            self.remove_item(bm, &old)?;
        }
        self.unlink(it.block)?;
        self.put_name(it.block, &name);
        self.link(dir, it.block);
        Ok(())
    }

    /// An empty, formatted disk (not bootable: `install` on the Amiga makes it so).
    pub fn format(hd: bool, ffs: bool, name: &[u8]) -> Self {
        let blocks = if hd { 3520 } else { 1760 };
        let root = blocks / 2;
        let mut v = Self { data: vec![0; blocks as usize * BS], blocks, root, flags: ffs as u8 };
        v.data[..4].copy_from_slice(&[b'D', b'O', b'S', ffs as u8]);
        let bm = root + 1;
        for b in 2..blocks {
            v.set_free(bm, b, b != root && b != bm);
        }
        v.seal(bm, 0);
        v.put(root, 0, T_HEADER);
        v.put(root, 12, SLOTS as u32);
        v.put(root, BM_FLAG, u32::MAX);
        v.put(root, BM_PAGE, bm);
        v.put_name(root, name);
        v.put(root, SEC_TYPE, ST_ROOT as u32);
        v.put_date(root, CREATE_DATE, now());
        v.touch(root);
        v
    }
}

fn linked(it: &Item) -> String {
    let n = host_name(&it.name);
    tr(&format!("„{n}”: hard link tartozik hozzá, itt nem törölhető."), &format!("\"{n}\" has a hard link, it cannot be deleted here."))
}

fn exists(path: &str) -> String {
    tr(&format!("Már létezik: {path}"), &format!("Already exists: {path}"))
}

/// "hsparwed" as the Amiga's `list` shows it; r, w, e and d are set when the bit is 0.
pub(crate) fn protection(p: u32) -> String {
    "hsparwed".chars().enumerate().map(|(i, c)| if ((p ^ 0x0F) >> (7 - i)) & 1 != 0 { c } else { '-' }).collect()
}

// ── dates: the Amiga keeps the local time, without a time zone ──

pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Unix seconds → days, minutes, ticks (1/50 s).
pub(crate) fn amiga_date(unix: i64) -> (u32, u32, u32) {
    let local = chrono::DateTime::from_timestamp(unix, 0).map_or(unix, |d| d.with_timezone(&chrono::Local).naive_local().and_utc().timestamp());
    let s = (local - EPOCH).max(0);
    ((s / 86400) as u32, (s % 86400 / 60) as u32, (s % 60 * 50) as u32)
}

pub(crate) fn unix_date(days: u32, mins: u32, ticks: u32) -> Option<i64> {
    use chrono::TimeZone;
    // day 0 is a disk made on an Amiga without a clock
    if days == 0 || days > 100_000 || mins >= 1440 || ticks >= 3000 {
        return None;
    }
    let s = EPOCH + days as i64 * 86400 + mins as i64 * 60 + (ticks / 50) as i64;
    let naive = chrono::DateTime::from_timestamp(s, 0)?.naive_utc();
    Some(chrono::Local.from_local_datetime(&naive).earliest().map_or(s, |d| d.timestamp()))
}

// ── names ──

fn parts(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter(|p| !p.is_empty())
}

/// "a/b/c" → ("a/b", "c")
fn split_path(path: &str) -> (&str, &str) {
    let p = path.trim_matches('/');
    p.rsplit_once('/').unwrap_or(("", p))
}

/// `{xx}` at the start of a text: the byte.
fn escape(s: &[char]) -> Option<u8> {
    match s {
        ['{', a, b, '}', ..] => Some((a.to_digit(16)? * 16 + b.to_digit(16)?) as u8),
        _ => None,
    }
}

/// Names Windows keeps for devices, with any extension ("AUX", "con.info").
fn reserved(name: &[u8]) -> bool {
    let stem = name.split(|b| *b == b'.').next().unwrap_or(name).to_ascii_lowercase();
    matches!(&stem[..], b"con" | b"prn" | b"aux" | b"nul") || (stem.len() == 4 && (stem.starts_with(b"com") || stem.starts_with(b"lpt")) && stem[3].is_ascii_digit())
}

/// Amiga name (Latin-1) → host file name.
pub fn host_name(name: &[u8]) -> String {
    let cs: Vec<char> = name.iter().map(|b| *b as char).collect();
    let mut out = String::new();
    for (i, &b) in name.iter().enumerate() {
        let edge = (i == 0 && b == b' ') || (i + 1 == name.len() && (b == b' ' || b == b'.'));
        let bad = b < 0x20 || (0x7F..0xA0).contains(&b) || b"\\/:*?\"<>|".contains(&b);
        if edge || bad || escape(&cs[i..]).is_some() || (i == 0 && reserved(name)) {
            out.push_str(&format!("{{{b:02x}}}"));
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Host file name → Amiga name. Characters outside Latin-1 become "-" (ő, ű: ö, ü).
pub fn amiga_name(s: &str) -> Result<Vec<u8>, String> {
    amiga_name_max(s, MAX_NAME)
}

/// The same for a file system with names of up to `max` characters.
pub fn amiga_name_max(s: &str, max: usize) -> Result<Vec<u8>, String> {
    let cs: Vec<char> = s.chars().collect();
    let mut v = vec![];
    let mut i = 0;
    while i < cs.len() {
        if let Some(b) = escape(&cs[i..]) {
            v.push(if b == b'/' || b == b':' || b == 0 { b'-' } else { b });
            i += 4;
            continue;
        }
        match cs[i] {
            'ő' => v.push(0xF6),
            'ű' => v.push(0xFC),
            'Ő' => v.push(0xD6),
            'Ű' => v.push(0xDC),
            // the accent of a decomposed letter (macOS)
            '\u{300}'..='\u{36F}' => {}
            ':' | '/' => v.push(b'-'),
            c if (c as u32) < 0x100 => v.push(c as u32 as u8),
            _ => v.push(b'-'),
        }
        i += 1;
    }
    if v.is_empty() {
        return Err(tr("Üres név.", "Empty name."));
    }
    if v.len() > max {
        return Err(tr(
            &format!("Túl hosszú név (ezen az Amiga lemezen legfeljebb {max} karakter): {s}"),
            &format!("Name too long ({max} characters at most on this Amiga disk): {s}"),
        ));
    }
    Ok(v)
}

// ── image files ──

pub fn is_adf(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("adf")
}

fn load(img: &Path) -> Result<Volume, String> {
    Volume::from_bytes(std::fs::read(img).map_err(|e| format!("{}: {e}", img.display()))?)
}

pub fn local_read<T>(img: &Path, f: impl FnOnce(&Volume) -> Result<T, String>) -> Result<T, String> {
    let _g = image_lock();
    f(&load(img)?)
}

pub fn local_change<T>(img: &Path, f: impl FnOnce(&mut Volume) -> Result<T, String>) -> Result<T, String> {
    let _g = image_lock();
    let mut v = load(img)?;
    let r = f(&mut v)?;
    save_image(img, &v.into_bytes())?;
    Ok(r)
}

/// A new, empty image. `name`: the disk's name, as typed.
pub fn create(path: &str, name: &str, ffs: bool, hd: bool) -> Result<(), String> {
    let name = amiga_name(name.trim())?;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| format!("{path}: {e}"))?;
    std::io::Write::write_all(&mut f, &Volume::format(hd, ffs, &name).into_bytes()).map_err(|e| format!("{path}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize) -> Vec<u8> {
        (0..n as u32).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    /// Every block is used exactly once or free, and every header has a good checksum.
    fn check(v: &Volume) {
        let bm = v.writable().unwrap();
        let mut used = HashSet::from([v.root, bm]);
        assert_eq!(v.sum(v.root), 0);
        let mut stack = vec![v.root];
        while let Some(d) = stack.pop() {
            for i in v.items(d).unwrap() {
                assert_eq!(v.sum(i.block), 0);
                assert_eq!(v.long(i.block, PARENT), d);
                let mut b = vec![i.block];
                if i.is_dir() {
                    stack.push(i.block);
                } else {
                    let (dt, ex) = v.file_blocks(i.block).unwrap();
                    for x in ex.iter().chain(dt.iter().filter(|_| !v.ffs())) {
                        assert_eq!(v.sum(*x), 0);
                    }
                    b.extend(dt);
                    b.extend(ex);
                }
                for x in b {
                    assert!(used.insert(x), "block {x} used twice");
                }
            }
        }
        for b in 2..v.blocks {
            assert_eq!(v.is_free(bm, b), !used.contains(&b), "block {b}");
        }
    }

    #[test]
    fn roundtrip_on_every_format() {
        for (hd, ffs) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut v = Volume::from_bytes(Volume::format(hd, ffs, b"Work").into_bytes()).unwrap();
            let free = v.free_blocks();
            assert_eq!(free, if hd { 3516 } else { 1756 });
            v.mkdir("Devs/Keymaps").unwrap();
            v.mkdir("devs").unwrap();
            let pay = v.payload();
            for n in [0, 1, pay, pay + 1, 72 * pay, 72 * pay + 1, 200_000] {
                v.write_file(&format!("Devs/f{n}"), &data(n), None).unwrap();
            }
            check(&v);
            for n in [0, 1, pay, pay + 1, 72 * pay, 72 * pay + 1, 200_000] {
                assert_eq!(v.read_file(&format!("DEVS/F{n}")).unwrap(), data(n));
            }
            assert_eq!(v.walk("").unwrap().len(), 9);
            assert_eq!(v.list("devs").unwrap()[0].name, "Keymaps");
            v.remove("Devs").unwrap();
            check(&v);
            assert_eq!(v.free_blocks(), free);
        }
    }

    #[test]
    fn many_entries_share_chains() {
        let mut v = Volume::format(false, true, b"x");
        for i in 0..300 {
            v.write_file(&format!("file{i}"), &[i as u8], None).unwrap();
        }
        for i in (0..300).step_by(3) {
            v.remove(&format!("file{i}")).unwrap();
        }
        check(&v);
        assert_eq!(v.list("").unwrap().len(), 200);
        assert_eq!(v.read_file("file299").unwrap(), [299u32 as u8]);
        assert!(v.read_file("file0").is_err());
    }

    #[test]
    fn rename_and_move() {
        let mut v = Volume::format(false, false, b"x");
        v.mkdir("a/b").unwrap();
        v.write_file("a/one", b"1", None).unwrap();
        v.write_file("two", b"2", None).unwrap();
        v.rename("a/one", "a/ONE", false).unwrap();
        assert_eq!(v.list("a").unwrap()[1].name, "ONE");
        assert!(v.rename("two", "a/one", false).is_err());
        assert!(v.rename("a", "a/b/c", false).is_err());
        assert!(v.rename("two", "a/b", true).is_err());
        v.rename("two", "a/one", true).unwrap();
        assert_eq!(v.read_file("a/one").unwrap(), b"2");
        v.rename("a", "z", false).unwrap();
        assert_eq!(v.read_file("z/one").unwrap(), b"2");
        check(&v);
    }

    #[test]
    fn full_disk_and_replacing() {
        let mut v = Volume::format(false, true, b"x");
        v.write_file("big", &data(800_000), None).unwrap();
        assert!(v.write_file("more", &data(200_000), None).is_err());
        let b = v.find("big").unwrap().unwrap().block;
        v.put(b, PROTECT, 0x50);
        v.block_mut(b)[COMMENT..COMMENT + 3].copy_from_slice(b"\x02hi");
        v.seal(b, CHECKSUM);
        // the old copy makes room for the new one
        v.write_file("BIG", &data(850_000), None).unwrap();
        let b = v.find("big").unwrap().unwrap().block;
        assert_eq!(v.long(b, PROTECT), 0x40);
        assert_eq!(&v.block(b)[COMMENT..COMMENT + 3], b"\x02hi");
        check(&v);
    }

    #[test]
    fn names_dates_and_bits() {
        for n in [&b"a:b"[..], b"What?", b"{41}", b".", b"..", b"AUX", b"con.info", b" x ", b"\xe9t\xe9", b"plain.txt"] {
            let h = host_name(n);
            assert!(!h.contains([':', '?']) && !h.ends_with(['.', ' ']), "{h}");
            if !n.contains(&b':') {
                assert_eq!(amiga_name(&h).unwrap(), n, "{h}");
            }
        }
        assert_eq!(host_name(b"AUX"), "{41}UX");
        assert_eq!(amiga_name("tükörfúrógép ő").unwrap(), b"t\xfck\xf6rf\xfar\xf3g\xe9p \xf6");
        assert!(amiga_name(&"x".repeat(31)).is_err());
        assert_eq!(protection(0), "----rwed");
        assert_eq!(protection(0x45), "-s--r-e-");
        let t = 1_700_000_000;
        let (d, m, k) = amiga_date(t);
        assert_eq!(unix_date(d, m, k), Some(t));
        let mut v = Volume::format(false, true, b"x");
        v.write_file("f", b"", Some(t)).unwrap();
        assert_eq!(v.stat("f"), Some((false, 0, Some(t))));
    }

    #[test]
    fn refuses_what_it_cannot_write_or_read() {
        let mut v = Volume::format(false, true, b"x");
        v.write_file("f", b"1", None).unwrap();
        let mut raw = v.into_bytes();
        raw[3] = 5; // directory cache
        let mut v = Volume::from_bytes(raw.clone()).unwrap();
        assert!(v.read_file("f").is_ok() && v.write_file("g", b"", None).is_err() && v.info().read_only);
        raw[3] = 1;
        let mut v = Volume::from_bytes(raw.clone()).unwrap();
        v.put(v.root, BM_FLAG, 0);
        assert!(v.read_file("f").is_ok() && v.remove("f").is_err());
        raw[0] = 0;
        assert!(Volume::from_bytes(raw).is_err());
        assert!(Volume::from_bytes(vec![0; 1000]).is_err());
    }

    #[test]
    fn damaged_links_end() {
        let mut v = Volume::format(false, true, b"x");
        v.mkdir("a").unwrap();
        let b = v.find("a").unwrap().unwrap().block;
        v.put(b, HASH_CHAIN, b);
        assert!(v.list("").is_err() && v.walk("").is_err());
        v.put(b, HASH_CHAIN, 99_999);
        assert!(v.list("").is_err());
    }
}
