//! Commodore disk images: .d64 (1541), .d71 (1571) and .d81 (1581), read and
//! written directly, without an outside tool. The image is a flat file of
//! 256-byte sectors; the BAM marks the free sectors, the directory is a chain
//! of sectors with eight 32-byte entries each, and a file is a chain of
//! sectors (2 bytes link + 254 bytes data).
//!
//! Every operation reads the whole image (at most ~800 KB), changes it in
//! memory and writes it back only when everything succeeded, so a full disk
//! or a damaged chain never leaves a half-written image behind.
//!
//! File names on the host: PETSCII letters become lower-case ASCII, the
//! characters that have no safe ASCII form are written as `{xx}` (hex), and
//! the file type is the extension: "game.prg", "{a0}{b2}---.del".

use crate::xfer::{Entry, Progress, CANCELLED};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    D64,
    D71,
    D81,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().trim_start_matches('.') {
            "d64" => Some(Kind::D64),
            "d71" => Some(Kind::D71),
            "d81" => Some(Kind::D81),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Kind::D64 => "d64",
            Kind::D71 => "d71",
            Kind::D81 => "d81",
        }
    }
    fn dir_track(self) -> u8 {
        if self == Kind::D81 { 40 } else { 18 }
    }
    /// First sector of the directory chain.
    fn dir_start(self) -> (u8, u8) {
        if self == Kind::D81 { (40, 3) } else { (18, 1) }
    }
    /// Sector interleave of file chains (the drive's own value).
    fn interleave(self) -> u8 {
        match self {
            Kind::D64 => 10,
            Kind::D71 => 6,
            Kind::D81 => 1,
        }
    }
    fn dir_interleave(self) -> u8 {
        if self == Kind::D81 { 1 } else { 3 }
    }
    /// Tracks the BAM describes and files may use (40/42-track D64: only 1-35).
    fn bam_tracks(self) -> u8 {
        match self {
            Kind::D64 => 35,
            Kind::D71 => 70,
            Kind::D81 => 80,
        }
    }
    /// Tracks that hold the directory / BAM and are not counted as free.
    fn system_track(self, t: u8) -> bool {
        t == self.dir_track() || (self == Kind::D71 && t == 53)
    }
    /// Offset of the 16-byte disk name and of the 5 bytes "ID" + $A0 + DOS type in the header sector.
    fn header_offsets(self) -> (usize, usize) {
        if self == Kind::D81 { (0x04, 0x16) } else { (0x90, 0xA2) }
    }
}

pub const PAD: u8 = 0xA0;

/// Sectors on a track.
fn sectors(kind: Kind, t: u8) -> u8 {
    if kind == Kind::D81 {
        return 40;
    }
    let t = if kind == Kind::D71 && t > 35 { t - 35 } else { t };
    match t {
        1..=17 => 21,
        18..=24 => 19,
        25..=30 => 18,
        _ => 17,
    }
}

/// File type names, by the low 3 bits of the type byte.
const TYPES: [&str; 6] = ["del", "seq", "prg", "usr", "rel", "cbm"];

fn type_of_ext(ext: &str) -> Option<u8> {
    TYPES.iter().position(|x| x.eq_ignore_ascii_case(ext)).map(|i| i as u8)
}

pub struct Image {
    kind: Kind,
    tracks: u8,
    data: Vec<u8>,
}

/// One used directory slot: where it is and its 30 bytes (type .. blocks).
#[derive(Clone)]
struct Slot {
    pos: (u8, u8, usize),
    raw: [u8; 30],
}

impl Slot {
    fn ftype(&self) -> u8 {
        self.raw[0]
    }
    fn start(&self) -> (u8, u8) {
        (self.raw[1], self.raw[2])
    }
    fn name(&self) -> &[u8] {
        &self.raw[3..19]
    }
    fn blocks(&self) -> u16 {
        u16::from_le_bytes([self.raw[28], self.raw[29]])
    }
}

/// The directory as the PETSCII editor sees it.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DirInfo {
    pub kind: String,
    /// Disk name, 16 PETSCII bytes ($A0 padded).
    pub name: Vec<u8>,
    /// The 5 bytes after the name: ID, $A0, DOS type ("00 2A").
    pub id: Vec<u8>,
    pub free: u32,
    /// Blocks of an empty disk (664 / 1328 / 3160): free + used.
    #[serde(default)]
    pub total: u32,
    pub max: usize,
    /// Changes when the directory changes: a save with an old one is refused.
    pub rev: String,
    pub entries: Vec<DirItem>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DirItem {
    /// Index in the listing when it was read; None = a new line.
    pub slot: Option<usize>,
    /// Type byte: bit 7 closed, bit 6 locked, bits 0-2 the type.
    pub ftype: u8,
    pub name: Vec<u8>,
    pub blocks: u16,
    /// A line without data (separator, directory art): its block count may be edited.
    #[serde(default)]
    pub art: bool,
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn pad16(name: &[u8]) -> [u8; 16] {
    let mut n = [PAD; 16];
    for (i, b) in name.iter().take(16).enumerate() {
        n[i] = *b;
    }
    n
}

impl Image {
    pub fn from_bytes(data: Vec<u8>, hint: Option<Kind>) -> Result<Self, String> {
        let (kind, tracks) = match data.len() {
            174848 | 175531 => (Kind::D64, 35),
            196608 | 197376 => (Kind::D64, 40),
            205312 | 206114 => (Kind::D64, 42),
            349696 | 351062 => (Kind::D71, 70),
            819200 | 822400 => (Kind::D81, 80),
            n => return Err(format!("not a D64 / D71 / D81 image ({n} bytes)")),
        };
        if let Some(h) = hint {
            if h != kind {
                return Err(format!("the file is named .{} but its size is that of a .{} image", h.name(), kind.name()));
            }
        }
        let img = Self { kind, tracks, data };
        let (t, s) = img.kind.dir_start();
        img.offset(t, s).ok_or("bad image")?;
        Ok(img)
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.data
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    fn offset(&self, t: u8, s: u8) -> Option<usize> {
        if t == 0 || t > self.tracks || s >= sectors(self.kind, t) {
            return None;
        }
        let mut off = 0usize;
        for tt in 1..t {
            off += sectors(self.kind, tt) as usize * 256;
        }
        Some(off + s as usize * 256)
    }

    fn sector(&self, t: u8, s: u8) -> Result<&[u8], String> {
        let o = self.offset(t, s).ok_or_else(|| format!("bad sector {t}/{s}"))?;
        Ok(&self.data[o..o + 256])
    }

    fn sector_mut(&mut self, t: u8, s: u8) -> Result<&mut [u8], String> {
        let o = self.offset(t, s).ok_or_else(|| format!("bad sector {t}/{s}"))?;
        Ok(&mut self.data[o..o + 256])
    }

    /// The header sector (disk name, ID).
    fn header_sector(&self) -> (u8, u8) {
        (self.kind.dir_track(), 0)
    }

    // ── BAM ──

    /// (offset of the free count, offset of the bitmap, bitmap sector) of a track.
    fn bam_loc(&self, t: u8) -> Option<((u8, u8), usize, (u8, u8), usize)> {
        if t == 0 || t > self.kind.bam_tracks() {
            return None;
        }
        match self.kind {
            Kind::D64 => {
                let o = 4 + 4 * (t as usize - 1);
                Some(((18, 0), o, (18, 0), o + 1))
            }
            Kind::D71 if t <= 35 => {
                let o = 4 + 4 * (t as usize - 1);
                Some(((18, 0), o, (18, 0), o + 1))
            }
            Kind::D71 => Some(((18, 0), 0xDD + (t as usize - 36), (53, 0), 3 * (t as usize - 36))),
            Kind::D81 => {
                let (sec, base) = if t <= 40 { (1, 1) } else { (2, 41) };
                let o = 0x10 + 6 * (t as usize - base);
                Some(((40, sec), o, (40, sec), o + 1))
            }
        }
    }

    fn is_free(&self, t: u8, s: u8) -> bool {
        let Some((_, _, bs, bo)) = self.bam_loc(t) else { return false };
        if s >= sectors(self.kind, t) {
            return false;
        }
        let Ok(sec) = self.sector(bs.0, bs.1) else { return false };
        sec[bo + (s / 8) as usize] & (1 << (s % 8)) != 0
    }

    fn set_free(&mut self, t: u8, s: u8, free: bool) -> Result<(), String> {
        let Some((cs, co, bs, bo)) = self.bam_loc(t) else { return Ok(()) };
        if s >= sectors(self.kind, t) || self.is_free(t, s) == free {
            return Ok(());
        }
        {
            let sec = self.sector_mut(bs.0, bs.1)?;
            let b = &mut sec[bo + (s / 8) as usize];
            if free { *b |= 1 << (s % 8) } else { *b &= !(1 << (s % 8)) }
        }
        let sec = self.sector_mut(cs.0, cs.1)?;
        sec[co] = if free { sec[co].saturating_add(1) } else { sec[co].saturating_sub(1) };
        Ok(())
    }

    /// "BLOCKS FREE." as the drive reports it (the directory tracks are not counted).
    pub fn free_blocks(&self) -> u32 {
        let mut n = 0u32;
        for t in 1..=self.kind.bam_tracks() {
            if self.kind.system_track(t) {
                continue;
            }
            if let Some((cs, co, _, _)) = self.bam_loc(t) {
                if let Ok(sec) = self.sector(cs.0, cs.1) {
                    n += sec[co] as u32;
                }
            }
        }
        n
    }

    /// Blocks of the disk when empty (the directory tracks are not counted, as by the drive).
    pub fn total_blocks(&self) -> u32 {
        (1..=self.kind.bam_tracks()).filter(|t| !self.kind.system_track(*t)).map(|t| sectors(self.kind, t) as u32).sum()
    }

    /// Tracks for file data, nearest to the directory first (what the drives do).
    fn alloc_order(&self) -> Vec<u8> {
        let max = self.kind.bam_tracks();
        let mut v = vec![];
        let add = |t: i32, v: &mut Vec<u8>| {
            if t >= 1 && t <= max as i32 && !self.kind.system_track(t as u8) && !v.contains(&(t as u8)) {
                v.push(t as u8);
            }
        };
        let dir = self.kind.dir_track() as i32;
        for d in 1..=max as i32 {
            add(dir - d, &mut v);
            add(dir + d, &mut v);
            if self.kind == Kind::D71 {
                add(53 - d, &mut v);
                add(53 + d, &mut v);
            }
        }
        v
    }

    /// Allocates the sector that follows `prev` in a file chain.
    fn alloc(&mut self, prev: Option<(u8, u8)>, order: &[u8]) -> Result<(u8, u8), String> {
        let il = self.kind.interleave();
        let start = prev.and_then(|(t, _)| order.iter().position(|x| *x == t)).unwrap_or(0);
        for i in 0..order.len() {
            let t = order[(start + i) % order.len()];
            let n = sectors(self.kind, t);
            let first = match prev {
                Some((pt, ps)) if pt == t => (ps + il) % n,
                _ => 0,
            };
            for k in 0..n {
                let s = (first + k) % n;
                if self.is_free(t, s) {
                    self.set_free(t, s, false)?;
                    return Ok((t, s));
                }
            }
        }
        Err(crate::settings::tr("A lemez megtelt.", "The disk is full."))
    }

    // ── chains ──

    /// The sectors of a chain, stopping at a loop or a bad link.
    fn chain(&self, t: u8, s: u8) -> Result<Vec<(u8, u8)>, String> {
        let mut out = vec![];
        let mut seen = HashSet::new();
        let (mut t, mut s) = (t, s);
        while t != 0 {
            if !seen.insert((t, s)) {
                return Err(format!("damaged file chain (loop at {t}/{s})"));
            }
            let sec = self.sector(t, s)?;
            out.push((t, s));
            (t, s) = (sec[0], sec[1]);
        }
        Ok(out)
    }

    fn read_chain(&self, t: u8, s: u8) -> Result<Vec<u8>, String> {
        let mut out = vec![];
        for (ct, cs) in self.chain(t, s)? {
            let sec = self.sector(ct, cs)?;
            if sec[0] != 0 {
                out.extend_from_slice(&sec[2..]);
            } else {
                let last = (sec[1] as usize).max(1);
                out.extend_from_slice(&sec[2..=last]);
            }
        }
        Ok(out)
    }

    fn chain_len(&self, t: u8, s: u8) -> u64 {
        let Ok(ch) = self.chain(t, s) else { return 0 };
        let Some(&(lt, ls)) = ch.last() else { return 0 };
        let last = self.sector(lt, ls).map(|x| (x[1] as u64).max(1) - 1).unwrap_or(0);
        (ch.len() as u64 - 1) * 254 + last
    }

    fn free_chain(&mut self, t: u8, s: u8) {
        let Ok(ch) = self.chain(t, s) else { return };
        for (ct, cs) in ch {
            // never the directory / BAM: separators point there
            if !self.kind.system_track(ct) {
                let _ = self.set_free(ct, cs, true);
            }
        }
    }

    // ── directory ──

    fn dir_sectors(&self) -> Result<Vec<(u8, u8)>, String> {
        let (t, s) = self.kind.dir_start();
        self.chain(t, s)
    }

    fn slots(&self) -> Result<Vec<Slot>, String> {
        let mut v = vec![];
        for (t, s) in self.dir_sectors()? {
            let sec = self.sector(t, s)?;
            for i in 0..8 {
                let mut raw = [0u8; 30];
                raw.copy_from_slice(&sec[i * 32 + 2..i * 32 + 32]);
                if raw[0] != 0 {
                    v.push(Slot { pos: (t, s, i), raw });
                }
            }
        }
        Ok(v)
    }

    fn max_entries(&self) -> usize {
        let t = self.kind.dir_track();
        let first = self.kind.dir_start().1 as usize;
        (sectors(self.kind, t) as usize - first) * 8
    }

    /// Adds a sector to the end of the directory chain.
    fn extend_dir(&mut self) -> Result<(u8, u8), String> {
        let dirs = self.dir_sectors()?;
        let &(lt, ls) = dirs.last().ok_or("no directory")?;
        let t = self.kind.dir_track();
        let n = sectors(self.kind, t);
        let first = self.kind.dir_start().1;
        let il = self.kind.dir_interleave();
        let mut found = None;
        for k in 0..n {
            let s = (ls + il + k) % n;
            if s >= first && !dirs.contains(&(t, s)) && self.is_free(t, s) {
                found = Some(s);
                break;
            }
        }
        let s = found.ok_or_else(|| crate::settings::tr("A könyvtár megtelt.", "The directory is full."))?;
        self.set_free(t, s, false)?;
        {
            let sec = self.sector_mut(t, s)?;
            sec.fill(0);
            sec[1] = 0xFF;
        }
        let last = self.sector_mut(lt, ls)?;
        last[0] = t;
        last[1] = s;
        Ok((t, s))
    }

    fn write_slot(&mut self, pos: (u8, u8, usize), raw: &[u8; 30]) -> Result<(), String> {
        let sec = self.sector_mut(pos.0, pos.1)?;
        sec[pos.2 * 32 + 2..pos.2 * 32 + 32].copy_from_slice(raw);
        Ok(())
    }

    fn free_slot(&mut self) -> Result<(u8, u8, usize), String> {
        for (t, s) in self.dir_sectors()? {
            let sec = self.sector(t, s)?;
            for i in 0..8 {
                if sec[i * 32 + 2] == 0 {
                    return Ok((t, s, i));
                }
            }
        }
        let (t, s) = self.extend_dir()?;
        Ok((t, s, 0))
    }

    fn header(&self) -> Result<(Vec<u8>, Vec<u8>), String> {
        let (t, s) = self.header_sector();
        let sec = self.sector(t, s)?;
        let (no, io) = self.kind.header_offsets();
        Ok((sec[no..no + 16].to_vec(), sec[io..io + 5].to_vec()))
    }

    fn set_header(&mut self, name: &[u8], id: &[u8]) -> Result<(), String> {
        let (t, s) = self.header_sector();
        let (no, io) = self.kind.header_offsets();
        let kind = self.kind;
        let sec = self.sector_mut(t, s)?;
        sec[no..no + 16].copy_from_slice(&pad16(name));
        for i in 0..5 {
            sec[io + i] = *id.get(i).unwrap_or(&PAD);
        }
        // the 1581 keeps the ID in its BAM sectors as well
        let (i1, i2) = (sec[io], sec[io + 1]);
        if kind == Kind::D81 {
            for bs in [1u8, 2] {
                let b = self.sector_mut(40, bs)?;
                b[4] = i1;
                b[5] = i2;
            }
        }
        Ok(())
    }

    /// The host file names of the entries, in directory order (duplicates get "~2", "~3"…).
    fn names(&self, slots: &[Slot]) -> Vec<String> {
        let mut seen = HashSet::new();
        slots
            .iter()
            .map(|sl| {
                let base = host_name(sl.name());
                let ext = TYPES.get((sl.ftype() & 7) as usize).copied().unwrap_or("prg");
                let mut n = format!("{base}.{ext}");
                let mut k = 2;
                while !seen.insert(n.to_lowercase()) {
                    n = format!("{base}~{k}.{ext}");
                    k += 1;
                }
                n
            })
            .collect()
    }

    fn find(&self, name: &str) -> Result<Slot, String> {
        let name = name.trim_start_matches('/');
        let slots = self.slots()?;
        let names = self.names(&slots);
        names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .map(|i| slots[i].clone())
            .ok_or_else(|| format!("not found: {name}"))
    }

    pub fn list(&self) -> Result<Vec<Entry>, String> {
        let slots = self.slots()?;
        let names = self.names(&slots);
        Ok(slots
            .iter()
            .zip(names)
            .map(|(sl, name)| {
                let (t, s) = sl.start();
                let size = if sl.ftype() & 7 == 0 && sl.blocks() == 0 { 0 } else { self.chain_len(t, s) };
                Entry { name, dir: false, size, mtime: None, perms: Some(type_label(sl.ftype())), link: false }
            })
            .collect())
    }

    pub fn read_file(&self, name: &str) -> Result<Vec<u8>, String> {
        let sl = self.find(name)?;
        match sl.ftype() & 7 {
            0 if sl.blocks() == 0 => Ok(vec![]),
            5 => Err("1581 partitions cannot be copied as a file".into()),
            _ => {
                let (t, s) = sl.start();
                self.read_chain(t, s)
            }
        }
    }

    fn scratch_slot(&mut self, sl: &Slot) -> Result<(), String> {
        let ft = sl.ftype() & 7;
        let (t, s) = sl.start();
        if ft != 5 && (ft != 0 || sl.blocks() > 0) {
            self.free_chain(t, s);
            if ft == 4 {
                // REL: the side sectors too
                let (st, ss) = (sl.raw[19], sl.raw[20]);
                if st != 0 {
                    self.free_chain(st, ss);
                }
            }
        }
        let mut raw = sl.raw;
        raw[0] = 0;
        self.write_slot(sl.pos, &raw)
    }

    pub fn remove(&mut self, name: &str) -> Result<(), String> {
        let sl = self.find(name)?;
        self.scratch_slot(&sl)
    }

    /// Writes a file under `name` (host form, with type extension); an existing
    /// file of the same name is replaced.
    pub fn write_file(&mut self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let (pname, ftype) = parse_upload_name(name)?;
        if ftype == 4 {
            return Err(crate::settings::tr("REL fájlt nem lehet a lemezre írni.", "REL files cannot be written to the disk."));
        }
        let slots = self.slots()?;
        for sl in &slots {
            if sl.ftype() & 7 != 0 && sl.name() == pname {
                self.scratch_slot(sl)?;
            }
        }
        let need = bytes.len().div_ceil(254).max(1);
        if need as u32 > self.free_blocks() {
            return Err(crate::settings::tr(
                &format!("Nincs elég hely a lemezen: {need} blokk kell, {} szabad.", self.free_blocks()),
                &format!("Not enough room on the disk: {need} blocks needed, {} free.", self.free_blocks()),
            ));
        }
        let pos = self.free_slot()?;
        let order = self.alloc_order();
        let mut chain = vec![];
        let mut prev = None;
        for _ in 0..need {
            let ts = self.alloc(prev, &order)?;
            chain.push(ts);
            prev = Some(ts);
        }
        for (i, &(t, s)) in chain.iter().enumerate() {
            let part = &bytes[(i * 254).min(bytes.len())..((i + 1) * 254).min(bytes.len())];
            let next = chain.get(i + 1).copied();
            let sec = self.sector_mut(t, s)?;
            sec.fill(0);
            match next {
                Some((nt, ns)) => {
                    sec[0] = nt;
                    sec[1] = ns;
                }
                None => {
                    sec[0] = 0;
                    sec[1] = (part.len() + 1) as u8;
                }
            }
            sec[2..2 + part.len()].copy_from_slice(part);
        }
        let mut raw = [0u8; 30];
        raw[0] = 0x80 | ftype;
        raw[1] = chain[0].0;
        raw[2] = chain[0].1;
        raw[3..19].copy_from_slice(&pname);
        raw[28..30].copy_from_slice(&(need as u16).to_le_bytes());
        self.write_slot(pos, &raw)
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        let sl = self.find(from)?;
        let base = to.trim_start_matches('/');
        let (stem, ext) = split_ext(base);
        let (name_part, ftype) = match ext.and_then(type_of_ext) {
            Some(ft) => (stem, Some(ft)),
            None => (base, None),
        };
        let pname = parse_name(strip_dup(name_part))?;
        let mut raw = sl.raw;
        raw[3..19].copy_from_slice(&pname);
        if let Some(ft) = ftype {
            if ft != sl.ftype() & 7 {
                if sl.ftype() & 7 == 4 || ft == 4 || sl.ftype() & 7 == 5 || ft == 5 {
                    return Err("the type of REL files and partitions cannot be changed".into());
                }
                raw[0] = (sl.ftype() & 0xF8) | ft;
            }
        }
        if raw[0] & 7 != 0 && self.slots()?.iter().any(|o| o.pos != sl.pos && o.ftype() & 7 != 0 && o.name() == pname) {
            return Err(format!("already exists: {to}"));
        }
        self.write_slot(sl.pos, &raw)
    }

    // ── the directory editor ──

    pub fn dir_info(&self) -> Result<DirInfo, String> {
        let slots = self.slots()?;
        let (name, id) = self.header()?;
        let dt = self.kind.dir_track();
        let mut h = Vec::with_capacity(slots.len() * 30 + 21);
        h.extend_from_slice(&name);
        h.extend_from_slice(&id);
        for sl in &slots {
            h.extend_from_slice(&sl.raw);
        }
        Ok(DirInfo {
            kind: self.kind.name().into(),
            name,
            id,
            free: self.free_blocks(),
            total: self.total_blocks(),
            max: self.max_entries(),
            rev: format!("{:016x}", fnv(&h)),
            entries: slots
                .iter()
                .enumerate()
                .map(|(i, sl)| DirItem {
                    slot: Some(i),
                    ftype: sl.ftype(),
                    name: sl.name().to_vec(),
                    blocks: sl.blocks(),
                    art: sl.ftype() & 7 == 0 && (sl.start().0 == dt || sl.start().0 == 0),
                })
                .collect(),
        })
    }

    /// Writes the directory the editor made: order, names, types, new lines
    /// and the header. Entries left out are scratched (their blocks freed).
    pub fn set_dir(&mut self, d: &DirInfo) -> Result<(), String> {
        let cur = self.dir_info()?;
        if cur.rev != d.rev {
            return Err(crate::settings::tr(
                "A lemez könyvtára közben megváltozott. Nyisd meg újra a szerkesztőt.",
                "The directory of the disk has changed meanwhile. Open the editor again.",
            ));
        }
        if d.entries.len() > self.max_entries() {
            return Err(format!("too many entries: {} (at most {})", d.entries.len(), self.max_entries()));
        }
        let slots = self.slots()?;
        let mut used = HashSet::new();
        let dt = self.kind.dir_track();
        let mut raws = vec![];
        for e in &d.entries {
            let mut raw = match e.slot {
                Some(i) => {
                    let sl = slots.get(i).ok_or("bad slot")?;
                    if !used.insert(i) {
                        return Err("an entry is listed twice".into());
                    }
                    let mut raw = sl.raw;
                    let old = sl.ftype() & 7;
                    let new = e.ftype & 7;
                    if old != new && (old == 4 || new == 4 || old == 5 || new == 5) {
                        return Err("the type of REL files and partitions cannot be changed".into());
                    }
                    raw[0] = e.ftype;
                    if cur.entries[i].art {
                        raw[28..30].copy_from_slice(&e.blocks.to_le_bytes());
                    }
                    raw
                }
                None => {
                    let mut raw = [0u8; 30];
                    // a line without data points at the header sector: a VALIDATE or
                    // a careless tool following it finds sectors that are in use anyway
                    raw[0] = e.ftype;
                    raw[1] = dt;
                    raw[2] = 0;
                    raw[28..30].copy_from_slice(&e.blocks.to_le_bytes());
                    raw
                }
            };
            if raw[0] == 0 {
                raw[0] = 0x80; // a type byte of 0 would be an empty slot
            }
            raw[3..19].copy_from_slice(&pad16(&e.name));
            raws.push(raw);
        }
        for (i, sl) in slots.iter().enumerate() {
            if !used.contains(&i) {
                self.scratch_slot(sl)?;
            }
        }
        // write the entries one after the other, extending the chain where needed
        while self.dir_sectors()?.len() * 8 < raws.len() {
            self.extend_dir()?;
        }
        let mut k = 0;
        for (t, s) in self.dir_sectors()? {
            for i in 0..8 {
                let raw = raws.get(k).copied().unwrap_or([0u8; 30]);
                self.write_slot((t, s, i), &raw)?;
                k += 1;
            }
        }
        self.set_header(&d.name, &d.id)
    }

    /// An empty, formatted disk.
    pub fn format(kind: Kind, name: &[u8], id: &[u8]) -> Self {
        let (size, tracks) = match kind {
            Kind::D64 => (174848, 35),
            Kind::D71 => (349696, 70),
            Kind::D81 => (819200, 80),
        };
        let mut img = Self { kind, tracks, data: vec![0; size] };
        let id2 = [*id.first().unwrap_or(&b'0'), *id.get(1).unwrap_or(&b'0')];
        match kind {
            Kind::D64 | Kind::D71 => {
                let h = img.sector_mut(18, 0).unwrap();
                h[0] = 18;
                h[1] = 1;
                h[2] = 0x41;
                h[3] = if kind == Kind::D71 { 0x80 } else { 0 };
                h[0x90..0xAB].fill(PAD);
                h[0xA5] = b'2';
                h[0xA6] = b'A';
            }
            Kind::D81 => {
                let h = img.sector_mut(40, 0).unwrap();
                h[0] = 40;
                h[1] = 3;
                h[2] = 0x44;
                h[0x04..0x1D].fill(PAD);
                h[0x19] = b'3';
                h[0x1A] = b'D';
                for (bs, link) in [(1u8, (40u8, 2u8)), (2, (0, 0xFF))] {
                    let b = img.sector_mut(40, bs).unwrap();
                    b[0] = link.0;
                    b[1] = link.1;
                    b[2] = 0x44;
                    b[3] = 0xBB;
                    b[6] = 0xC0;
                }
            }
        }
        // every sector free…
        for t in 1..=kind.bam_tracks() {
            let n = sectors(kind, t);
            let (cs, co, bs, bo) = img.bam_loc(t).unwrap();
            let free = !(kind == Kind::D71 && t == 53);
            img.sector_mut(cs.0, cs.1).unwrap()[co] = if free { n } else { 0 };
            let bm = img.sector_mut(bs.0, bs.1).unwrap();
            for s in 0..n {
                if free {
                    bm[bo + (s / 8) as usize] |= 1 << (s % 8);
                }
            }
        }
        // …but the header, the BAM and the first directory sector
        let (dt, ds) = kind.dir_start();
        for s in 0..=ds {
            img.set_free(dt, s, false).unwrap();
        }
        {
            let d = img.sector_mut(dt, ds).unwrap();
            d[0] = 0;
            d[1] = 0xFF;
        }
        let mut idb = [id2[0], id2[1], PAD, 0, 0];
        idb[3] = if kind == Kind::D81 { b'3' } else { b'2' };
        idb[4] = if kind == Kind::D81 { b'D' } else { b'A' };
        img.set_header(name, &idb).unwrap();
        img
    }
}

fn type_label(ftype: u8) -> String {
    let t = TYPES.get((ftype & 7) as usize).copied().unwrap_or("???").to_uppercase();
    format!("{}{}{}", if ftype & 0x80 == 0 { "*" } else { "" }, t, if ftype & 0x40 != 0 { "<" } else { "" })
}

// ── names ──

/// PETSCII bytes that stay themselves in a host file name.
fn plain(b: u8) -> bool {
    b.is_ascii_digit() || b" !#$%&'()+,-.;=@[]".contains(&b)
}

/// 16 name bytes → "game", "{a0}{b2}---" (the $A0 padding is dropped).
pub fn host_name(name: &[u8]) -> String {
    let mut end = name.len();
    while end > 0 && name[end - 1] == PAD {
        end -= 1;
    }
    let n = &name[..end];
    let mut out = String::new();
    for (i, &b) in n.iter().enumerate() {
        let edge = (i == 0 && b == b' ') || (i + 1 == n.len() && (b == b' ' || b == b'.'));
        if (0x41..=0x5A).contains(&b) {
            out.push((b + 0x20) as char);
        } else if plain(b) && !edge {
            out.push(b as char);
        } else {
            out.push_str(&format!("{{{b:02x}}}"));
        }
    }
    if out.is_empty() {
        out.push_str("{a0}");
    }
    out
}

/// "game", "{a0}x" → 16 PETSCII bytes. Letters of either case become PETSCII
/// letters; characters PETSCII does not have become "-".
pub fn parse_name(s: &str) -> Result<[u8; 16], String> {
    let mut v = vec![];
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '{' && i + 3 < cs.len() && cs[i + 3] == '}' {
            let hex: String = cs[i + 1..i + 3].iter().collect();
            if let Ok(b) = u8::from_str_radix(&hex, 16) {
                v.push(b);
                i += 4;
                continue;
            }
        }
        v.push(match c {
            'a'..='z' => c as u8 - 0x20,
            'A'..='Z' => c as u8,
            c if c.is_ascii() && (plain(c as u8) || "*?:\"/<>".contains(c)) => c as u8,
            _ => b'-',
        });
        i += 1;
    }
    if v.len() > 16 {
        return Err(crate::settings::tr(
            &format!("Túl hosszú név (legfeljebb 16 karakter): {s}"),
            &format!("Name too long (16 characters at most): {s}"),
        ));
    }
    Ok(pad16(&v))
}

fn split_ext(s: &str) -> (&str, Option<&str>) {
    match s.rfind('.') {
        Some(i) if i > 0 => (&s[..i], Some(&s[i + 1..])),
        _ => (s, None),
    }
}

/// "name~2" → "name" (the suffix of duplicate names in the listing).
fn strip_dup(s: &str) -> &str {
    if let Some(i) = s.rfind('~') {
        if i > 0 && s[i + 1..].chars().all(|c| c.is_ascii_digit()) && i + 1 < s.len() {
            return &s[..i];
        }
    }
    s
}

/// A file copied to the disk: its name (cut to 16 characters) and type (by the extension; else PRG).
fn parse_upload_name(path: &str) -> Result<([u8; 16], u8), String> {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let (stem, ext) = split_ext(base);
    let (name, ft) = match ext.and_then(type_of_ext) {
        Some(ft) => (stem, ft),
        None => (base, 2),
    };
    let name = strip_dup(name);
    match parse_name(name) {
        Ok(n) => Ok((n, ft)),
        Err(_) => {
            // too long: cut it (a {xx} is never split)
            let mut cut = String::new();
            for c in name.chars() {
                let mut t = cut.clone();
                t.push(c);
                if parse_name(&t).is_err() {
                    break;
                }
                cut = t;
            }
            Ok((parse_name(&cut)?, ft))
        }
    }
}

// ── disk images in the local file pane ──
//
// The local pane opens a disk image like a folder: "/c64/games.d64" lists the
// image, "/c64/games.d64/game.prg" is a file in it.

/// A local path that is a disk image or in one: (the image file, the name in it).
pub fn split_local(path: &str) -> Option<(PathBuf, Option<String>)> {
    let comps: Vec<_> = Path::new(path).components().collect();
    let mut acc = PathBuf::new();
    for (i, c) in comps.iter().enumerate() {
        acc.push(c);
        let is_img = acc.extension().and_then(|e| Kind::parse(&e.to_string_lossy())).is_some();
        if is_img && acc.is_file() {
            let rest: Vec<String> = comps[i + 1..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            return Some((acc, if rest.is_empty() { None } else { Some(rest.join("/")) }));
        }
    }
    None
}

/// A file in a disk image: (the image, the name). None for a plain path or the image itself.
pub fn in_image(path: &str) -> Option<(PathBuf, String)> {
    match split_local(path) {
        Some((img, Some(name))) => Some((img, name)),
        _ => None,
    }
}

/// A local path the pane lists as a disk image (the image itself).
pub fn image_root(path: &str) -> Option<PathBuf> {
    match split_local(path) {
        Some((img, None)) => Some(img),
        _ => None,
    }
}

fn load_local(img: &Path) -> Result<Image, String> {
    let bytes = std::fs::read(img).map_err(|e| format!("{}: {e}", img.display()))?;
    Image::from_bytes(bytes, img.extension().and_then(|e| Kind::parse(&e.to_string_lossy())))
}

pub fn local_read<T>(img: &Path, f: impl FnOnce(&Image) -> Result<T, String>) -> Result<T, String> {
    let _g = image_lock();
    f(&load_local(img)?)
}

pub fn local_change<T>(img: &Path, f: impl FnOnce(&mut Image) -> Result<T, String>) -> Result<T, String> {
    let _g = image_lock();
    let mut i = load_local(img)?;
    let r = f(&mut i)?;
    save_image(img, &i.into_bytes())?;
    Ok(r)
}

/// Size of a file in an image, or None when there is no such file.
pub fn local_size(img: &Path, name: &str) -> Option<u64> {
    local_read(img, |i| Ok(i.list()?.into_iter().find(|e| e.name.eq_ignore_ascii_case(name)).map(|e| e.size))).ok().flatten()
}

pub fn no_folders() -> String {
    crate::settings::tr("A Commodore lemezképeken nincsenek mappák.", "Commodore disk images have no folders.")
}

// ── the connection ──

/// One lock for every disk image operation (a tab's connection and the local
/// pane may work on the same image). Held only around synchronous work.
static IMAGE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn image_lock() -> std::sync::MutexGuard<'static, ()> {
    IMAGE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Cbm {
    path: PathBuf,
    hint: Option<Kind>,
}

fn not_root(path: &str) -> Result<&str, String> {
    let p = path.trim_start_matches('/');
    if p.is_empty() || p.contains('/') {
        return Err(format!("not found: {path}"));
    }
    Ok(p)
}

/// Writes the image through a temporary file; when that cannot replace the
/// image (an emulator holds it open on Windows), directly.
pub(crate) fn save_image(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("filestar-tmp");
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn create(path: &str, kind: &str, name: &[u8], id: &[u8]) -> Result<(), String> {
    let kind = Kind::parse(kind).ok_or("unknown disk type")?;
    let p = Path::new(path);
    if p.exists() {
        return Err(format!("already exists: {path}"));
    }
    std::fs::write(p, Image::format(kind, name, id).into_bytes()).map_err(|e| format!("{path}: {e}"))
}

impl Cbm {
    pub async fn open(image: &str) -> Result<(Self, String), String> {
        let image = image.trim().trim_matches('"').to_string();
        if image.is_empty() {
            return Err("disk image file missing".into());
        }
        let path = PathBuf::from(&image);
        if !path.is_file() {
            return Err(format!("disk image not found: {image}"));
        }
        let hint = path.extension().and_then(|e| Kind::parse(&e.to_string_lossy()));
        let me = Self { path, hint };
        me.load()?;
        Ok((me, "/".into()))
    }

    fn load(&self) -> Result<Image, String> {
        let bytes = std::fs::read(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        Image::from_bytes(bytes, self.hint)
    }

    async fn read<T>(&self, f: impl FnOnce(&Image) -> Result<T, String>) -> Result<T, String> {
        let _g = image_lock();
        f(&self.load()?)
    }

    async fn change<T>(&self, f: impl FnOnce(&mut Image) -> Result<T, String>) -> Result<T, String> {
        let _g = image_lock();
        let mut img = self.load()?;
        let r = f(&mut img)?;
        save_image(&self.path, &img.into_bytes())?;
        Ok(r)
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        if !path.trim_matches('/').is_empty() {
            return Err(format!("not found: {path}"));
        }
        self.read(|i| i.list()).await
    }

    pub async fn mkdir(&self, _path: &str) -> Result<(), String> {
        Err(no_folders())
    }

    pub async fn remove(&self, path: &str) -> Result<(), String> {
        let p = not_root(path)?.to_string();
        self.change(|i| i.remove(&p)).await
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let (f, t) = (not_root(from)?.to_string(), not_root(to)?.to_string());
        self.change(|i| i.rename(&f, &t)).await
    }

    pub async fn download(&self, remote: &str, local: &str, p: Progress) -> Result<(), String> {
        p.check()?;
        let r = not_root(remote)?.to_string();
        let bytes = self.read(|i| i.read_file(&r)).await?;
        tokio::fs::write(local, &bytes).await.map_err(|e| format!("{local}: {e}"))?;
        p.add(bytes.len() as u64).or_else(|e| if e == CANCELLED { Ok(()) } else { Err(e) })
    }

    pub async fn upload(&self, local: &str, remote: &str, p: Progress) -> Result<(), String> {
        p.check()?;
        let r = not_root(remote)?.to_string();
        let bytes = tokio::fs::read(local).await.map_err(|e| format!("{local}: {e}"))?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err(crate::settings::tr("A fájl túl nagy a lemezhez.", "The file is too large for the disk."));
        }
        let n = bytes.len() as u64;
        self.change(|i| i.write_file(&r, &bytes)).await?;
        p.add(n).or_else(|e| if e == CANCELLED { Ok(()) } else { Err(e) })
    }

    pub async fn dir_info(&self) -> Result<DirInfo, String> {
        self.read(|i| i.dir_info()).await
    }

    pub async fn set_dir(&self, d: DirInfo) -> Result<DirInfo, String> {
        self.change(|i| {
            i.set_dir(&d)?;
            i.dir_info()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> Vec<u8> {
        parse_name(s).unwrap().to_vec()
    }

    #[test]
    fn local_paths_in_images() {
        let dir = std::env::temp_dir().join(format!("filestar-cbm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("Test.D64");
        let p = img.display().to_string();
        create(&p, "d64", &name("t"), b"01").unwrap();
        assert_eq!(image_root(&p).as_deref(), Some(img.as_path()));
        let inner = img.join("game.prg").display().to_string();
        let (i, n) = in_image(&inner).unwrap();
        assert_eq!((i.as_path(), n.as_str()), (img.as_path(), "game.prg"));
        assert!(in_image(&dir.join("plain.prg").display().to_string()).is_none());
        local_change(&img, |i| i.write_file("game.prg", &[1, 2, 3])).unwrap();
        assert_eq!(local_size(&img, "GAME.prg"), Some(3));
        assert_eq!(local_size(&img, "other.prg"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_have_the_right_free_space() {
        assert_eq!(Image::format(Kind::D64, &name("test"), b"01").free_blocks(), 664);
        assert_eq!(Image::format(Kind::D71, &name("test"), b"01").free_blocks(), 1328);
        assert_eq!(Image::format(Kind::D81, &name("test"), b"01").free_blocks(), 3160);
        for (k, n) in [(Kind::D64, 664), (Kind::D71, 1328), (Kind::D81, 3160)] {
            assert_eq!(Image::format(k, &name("t"), b"01").total_blocks(), n);
        }
    }

    #[test]
    fn formatted_image_is_recognised() {
        for k in [Kind::D64, Kind::D71, Kind::D81] {
            let img = Image::format(k, &name("my disk"), b"ab");
            let img = Image::from_bytes(img.into_bytes(), Some(k)).unwrap();
            let d = img.dir_info().unwrap();
            assert_eq!(host_name(&d.name), "my disk");
            assert_eq!(&d.id[..2], b"ab");
            assert!(d.entries.is_empty());
        }
    }

    #[test]
    fn write_read_delete_roundtrip() {
        for k in [Kind::D64, Kind::D71, Kind::D81] {
            let mut img = Image::format(k, &name("x"), b"01");
            let free = img.free_blocks();
            let data: Vec<u8> = (0..30_000u32).map(|i| (i * 7 + i / 254) as u8).collect();
            img.write_file("Game.PRG", &data).unwrap();
            img.write_file("notes.seq", b"hello").unwrap();
            img.write_file("empty.usr", b"").unwrap();
            let l = img.list().unwrap();
            let names: Vec<_> = l.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, ["game.prg", "notes.seq", "empty.usr"]);
            assert_eq!(l[0].size, 30_000);
            assert_eq!(img.read_file("game.prg").unwrap(), data);
            assert_eq!(img.read_file("notes.seq").unwrap(), b"hello");
            assert_eq!(img.read_file("empty.usr").unwrap(), b"");
            assert_eq!(img.free_blocks(), free - 119 - 1 - 1);
            // replacing a file frees the old blocks
            img.write_file("game.prg", b"short").unwrap();
            assert_eq!(img.free_blocks(), free - 3);
            for n in ["game.prg", "notes.seq", "empty.usr"] {
                img.remove(n).unwrap();
            }
            assert_eq!(img.free_blocks(), free);
            assert!(img.list().unwrap().is_empty());
        }
    }

    #[test]
    fn disk_full_is_reported_without_damage() {
        let mut img = Image::format(Kind::D64, &name("x"), b"01");
        img.write_file("big.prg", &vec![1u8; 600 * 254]).unwrap();
        let before = img.data.clone();
        assert!(img.write_file("more.prg", &vec![1u8; 100 * 254]).is_err());
        assert!(img.data == before, "a refused write changes nothing");
        assert_eq!(img.read_file("big.prg").unwrap().len(), 600 * 254);
    }

    #[test]
    fn directory_grows_past_one_sector_and_to_the_limit() {
        let mut img = Image::format(Kind::D64, &name("x"), b"01");
        for i in 0..144 {
            img.write_file(&format!("f{i}.prg"), &[i as u8]).unwrap();
        }
        assert_eq!(img.list().unwrap().len(), 144);
        assert!(img.write_file("one-more.prg", b"x").is_err());
        assert_eq!(img.read_file("f100.prg").unwrap(), [100]);
    }

    #[test]
    fn names_roundtrip() {
        let raw = [0xA0, 0xB2, b'-', b'-', b'A', b' ', b'.', PAD, PAD, PAD, PAD, PAD, PAD, PAD, PAD, PAD];
        let h = host_name(&raw);
        assert_eq!(h, "{a0}{b2}--a {2e}");
        assert_eq!(parse_name(&h).unwrap(), raw);
        assert_eq!(&parse_name("Hello World").unwrap()[..11], b"HELLO WORLD");
        assert!(parse_name("this name is far too long").is_err());
        let (n, t) = parse_upload_name("/x/a very long file name here.seq").unwrap();
        assert_eq!(t, 1);
        assert_eq!(&n, b"A VERY LONG FILE");
    }

    #[test]
    fn duplicate_names_get_a_suffix() {
        let mut img = Image::format(Kind::D64, &name("x"), b"01");
        let mut d = img.dir_info().unwrap();
        for _ in 0..3 {
            d.entries.push(DirItem { slot: None, ftype: 0x80, name: name("----"), blocks: 0, art: true });
        }
        img.set_dir(&d).unwrap();
        let names: Vec<_> = img.list().unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["----.del", "----~2.del", "----~3.del"]);
        img.rename("----~2.del", "====.del").unwrap();
        // the listing is renumbered: the last "----" is "~2" now
        img.remove("----~2.del").unwrap();
        let names: Vec<_> = img.list().unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["----.del", "====.del"]);
    }

    #[test]
    fn editor_reorders_adds_and_scratches() {
        let mut img = Image::format(Kind::D81, &name("x"), b"01");
        let free = img.free_blocks();
        img.write_file("one.prg", &[1; 1000]).unwrap();
        img.write_file("two.prg", &[2; 10]).unwrap();
        img.write_file("three.prg", &[3; 10]).unwrap();
        let mut d = img.dir_info().unwrap();
        // three first, a separator, one; two is dropped (scratched)
        let three = d.entries[2].clone();
        let mut one = d.entries[0].clone();
        one.name = name("first");
        one.ftype = 0xC2; // locked
        d.entries = vec![three, DirItem { slot: None, ftype: 0x80, name: vec![0x60; 16], blocks: 7, art: true }, one];
        d.name = name("art disk");
        img.set_dir(&d).unwrap();
        let l = img.list().unwrap();
        let names: Vec<_> = l.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["three.prg", "{60}{60}{60}{60}{60}{60}{60}{60}{60}{60}{60}{60}{60}{60}{60}{60}.del", "first.prg"]);
        assert_eq!(l[2].perms.as_deref(), Some("PRG<"));
        assert_eq!(img.read_file("first.prg").unwrap(), vec![1; 1000]);
        assert_eq!(img.free_blocks(), free - 4 - 1);
        let d2 = img.dir_info().unwrap();
        assert_eq!(d2.entries[1].blocks, 7);
        assert!(d2.entries[1].art);
        assert_eq!(host_name(&d2.name), "art disk");
        // a stale revision is refused
        assert!(img.set_dir(&d).is_err());
        // removing the separator never frees the header sector
        img.remove(&names[1]).unwrap();
        assert_eq!(img.free_blocks(), free - 4 - 1);
        assert!(!img.is_free(40, 0));
    }
}
