//! The bytes of a hard disk image file: the file as it is (.hdf), or a virtual
//! disk (.vhd, as WinUAE makes them) of fixed or growing ("dynamic") size.

use crate::settings::tr;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

const SECTOR: u64 = 512;
/// A block of a dynamic disk that is not in the file: all zeros.
const NONE: u32 = u32::MAX;

struct Dynamic {
    /// The sector each block starts at in the file: a bitmap of its written sectors, then the data.
    table: Vec<u32>,
    table_at: u64,
    block: u64,
    bitmap: u64,
    footer: [u8; 512],
    /// Where the footer is; the next block goes there.
    end: u64,
}

pub struct Img {
    file: File,
    pos: u64,
    size: u64,
    dynamic: Option<Arc<Mutex<Dynamic>>>,
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}

fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

/// The checksum at `o` is right.
fn sum_ok(b: &[u8], o: usize) -> bool {
    let sum = b.iter().enumerate().filter(|(i, _)| !(o..o + 4).contains(i)).fold(0u32, |s, (_, b)| s.wrapping_add(*b as u32));
    !sum == be32(b, o)
}

fn read_at(f: &mut File, at: u64, b: &mut [u8]) -> io::Result<()> {
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(b)
}

fn write_at(f: &mut File, at: u64, b: &[u8]) -> io::Result<()> {
    f.seek(SeekFrom::Start(at))?;
    f.write_all(b)
}

impl Img {
    pub fn raw(file: File, size: u64) -> Self {
        Self { file, pos: 0, size, dynamic: None }
    }

    /// Recognised by its contents, not by its name.
    pub fn open(mut file: File) -> Result<Self, String> {
        let bad = |e: &str| tr(&format!("Hibás VHD lemezkép ({e})."), &format!("Damaged VHD image ({e})."));
        let io = |e: io::Error| e.to_string();
        let len = file.metadata().map_err(io)?.len();
        let mut footer = [0u8; 512];
        if len >= SECTOR {
            read_at(&mut file, len - SECTOR, &mut footer).map_err(io)?;
        }
        if &footer[..8] != b"conectix" || !sum_ok(&footer, 64) {
            return Ok(Self::raw(file, len));
        }
        let size = be64(&footer, 48);
        match be32(&footer, 60) {
            2 => return Ok(Self::raw(file, size.min(len - SECTOR))),
            3 => {}
            _ => return Err(tr("A különbségi (differencing) VHD nem nyitható meg.", "A differencing VHD cannot be opened.")),
        }
        let mut head = [0u8; 1024];
        read_at(&mut file, be64(&footer, 16), &mut head).map_err(io)?;
        if &head[..8] != b"cxsparse" || !sum_ok(&head, 36) {
            return Err(bad("header"));
        }
        let (table_at, count, block) = (be64(&head, 16), be32(&head, 28) as u64, be32(&head, 32) as u64);
        if !block.is_power_of_two() || !(SECTOR..=1 << 28).contains(&block) || size.div_ceil(block) > count || table_at.saturating_add(count * 4) > len {
            return Err(bad("block table"));
        }
        let mut b = vec![0u8; count as usize * 4];
        read_at(&mut file, table_at, &mut b).map_err(io)?;
        let bitmap = (block / SECTOR).div_ceil(8).next_multiple_of(SECTOR);
        let table: Vec<u32> = b.chunks_exact(4).map(|c| be32(c, 0)).collect();
        if table.iter().any(|t| *t != NONE && *t as u64 * SECTOR + bitmap + block > len - SECTOR) {
            return Err(bad("block outside the file"));
        }
        let d = Dynamic { table, table_at, block, bitmap, footer, end: len - SECTOR };
        Ok(Self { file, pos: 0, size, dynamic: Some(Arc::new(Mutex::new(d))) })
    }

    /// Of the disk in it, not of the file.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The same image, from its start.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self { file: self.file.try_clone()?, pos: 0, size: self.size, dynamic: self.dynamic.clone() })
    }

    /// How much of `n` bytes can be done from here: to the end of the disk.
    fn left(&self, n: usize) -> usize {
        (n as u64).min(self.size.saturating_sub(self.pos)) as usize
    }
}

impl Dynamic {
    /// (block, offset in it, how much of `n` is in it)
    fn place(&self, pos: u64, n: usize) -> (usize, u64, usize) {
        let off = pos % self.block;
        ((pos / self.block) as usize, off, (n as u64).min(self.block - off) as usize)
    }

    /// The bytes of the bitmap for `n` bytes from `off`, and where they are.
    fn bits(&self, f: &mut File, at: u64, off: u64, n: usize) -> io::Result<(u64, Vec<u8>)> {
        let (first, last) = (off / SECTOR / 8, (off + n as u64 - 1) / SECTOR / 8);
        let mut b = vec![0u8; (last - first + 1) as usize];
        read_at(f, at + first, &mut b)?;
        Ok((first, b))
    }

    fn read(&self, f: &mut File, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
        let (k, off, n) = self.place(pos, buf.len());
        if self.table[k] == NONE {
            buf[..n].fill(0);
            return Ok(n);
        }
        let at = self.table[k] as u64 * SECTOR;
        read_at(f, at + self.bitmap + off, &mut buf[..n])?;
        let (first, bits) = self.bits(f, at, off, n)?;
        for (i, b) in buf[..n].iter_mut().enumerate() {
            let s = (off + i as u64) / SECTOR;
            if bits[(s / 8 - first) as usize] & (0x80 >> (s % 8)) == 0 {
                *b = 0;
            }
        }
        Ok(n)
    }

    fn write(&mut self, f: &mut File, pos: u64, buf: &[u8]) -> io::Result<usize> {
        let (k, off, n) = self.place(pos, buf.len());
        if self.table[k] == NONE {
            if buf[..n].iter().all(|b| *b == 0) {
                return Ok(n);
            }
            // the new end first and the table last: cut short, the file is still the old disk
            let at = self.end.next_multiple_of(SECTOR);
            let sector = u32::try_from(at / SECTOR).ok().filter(|s| *s != NONE).ok_or(io::ErrorKind::FileTooLarge)?;
            let end = at + self.bitmap + self.block;
            write_at(f, end, &self.footer)?;
            self.end = end;
            write_at(f, at, &vec![0; self.bitmap as usize])?;
            write_at(f, self.table_at + k as u64 * 4, &sector.to_be_bytes())?;
            self.table[k] = sector;
        }
        let at = self.table[k] as u64 * SECTOR;
        let (first, mut bits) = self.bits(f, at, off, n)?;
        let old = bits.clone();
        let (from, to) = (off / SECTOR, (off + n as u64 - 1) / SECTOR);
        for s in from..=to {
            let (byte, bit) = ((s / 8 - first) as usize, 0x80 >> (s % 8));
            if bits[byte] & bit == 0 {
                // the rest of a sector used for the first time is zeros
                if s * SECTOR < off || (s + 1) * SECTOR > off + n as u64 {
                    write_at(f, at + self.bitmap + s * SECTOR, &[0; SECTOR as usize])?;
                }
                bits[byte] |= bit;
            }
        }
        write_at(f, at + self.bitmap + off, &buf[..n])?;
        if bits != old {
            write_at(f, at + first, &bits)?;
        }
        Ok(n)
    }
}

impl Read for Img {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.left(buf.len());
        if n == 0 {
            return Ok(0);
        }
        let done = match &self.dynamic {
            Some(d) => d.lock().unwrap_or_else(|e| e.into_inner()).read(&mut self.file, self.pos, &mut buf[..n])?,
            None => {
                self.file.seek(SeekFrom::Start(self.pos))?;
                self.file.read(&mut buf[..n])?
            }
        };
        self.pos += done as u64;
        Ok(done)
    }
}

impl Write for Img {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.left(buf.len());
        if n == 0 {
            return Ok(0);
        }
        let done = match &self.dynamic {
            Some(d) => d.lock().unwrap_or_else(|e| e.into_inner()).write(&mut self.file, self.pos, &buf[..n])?,
            None => {
                self.file.seek(SeekFrom::Start(self.pos))?;
                self.file.write(&buf[..n])?
            }
        };
        self.pos += done as u64;
        Ok(done)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for Img {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.size.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = p.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

/// A .vhd of a raw disk, for the tests.
#[cfg(test)]
pub fn make(raw: &[u8], dynamic: bool) -> Vec<u8> {
    fn seal(b: &mut [u8], o: usize) {
        let s = b.iter().fold(0u32, |s, b| s.wrapping_add(*b as u32));
        b[o..o + 4].copy_from_slice(&(!s).to_be_bytes());
    }
    const BLOCK: usize = 2 << 20;
    let mut footer = vec![0u8; 512];
    footer[..8].copy_from_slice(b"conectix");
    footer[8..16].copy_from_slice(&[0, 0, 0, 2, 0, 1, 0, 0]);
    footer[16..24].copy_from_slice(&if dynamic { 512u64 } else { u64::MAX }.to_be_bytes());
    footer[28..40].copy_from_slice(b"test\0\x01\0\0Wi2k");
    footer[40..48].copy_from_slice(&(raw.len() as u64).to_be_bytes());
    footer[48..56].copy_from_slice(&(raw.len() as u64).to_be_bytes());
    let cyl = (raw.len() / 512 / (4 * 17)) as u16;
    footer[56..58].copy_from_slice(&cyl.to_be_bytes());
    footer[58..60].copy_from_slice(&[4, 17]);
    footer[60..64].copy_from_slice(&if dynamic { 3u32 } else { 2 }.to_be_bytes());
    seal(&mut footer, 64);
    if !dynamic {
        return [raw, &footer].concat();
    }
    let count = raw.len().div_ceil(BLOCK);
    let mut head = vec![0u8; 1024];
    head[..8].copy_from_slice(b"cxsparse");
    head[8..16].fill(0xff);
    head[16..24].copy_from_slice(&1536u64.to_be_bytes());
    head[24..28].copy_from_slice(&[0, 1, 0, 0]);
    head[28..32].copy_from_slice(&(count as u32).to_be_bytes());
    head[32..36].copy_from_slice(&(BLOCK as u32).to_be_bytes());
    seal(&mut head, 36);
    let mut table = vec![0xffu8; (count * 4).next_multiple_of(512)];
    let mut data: Vec<u8> = vec![];
    let start = 1536 + table.len();
    for (i, b) in raw.chunks(BLOCK).enumerate().filter(|(_, b)| b.iter().any(|x| *x != 0)) {
        table[i * 4..i * 4 + 4].copy_from_slice(&(((start + data.len()) / 512) as u32).to_be_bytes());
        let mut bits = vec![0u8; 512];
        for (s, _) in b.chunks(512).enumerate().filter(|(_, c)| c.iter().any(|x| *x != 0)) {
            bits[s / 8] |= 0x80 >> (s % 8);
        }
        data.extend(bits);
        data.extend(b);
        data.resize(data.len().next_multiple_of(BLOCK + 512), 0);
    }
    [&footer[..], &head, &table, &data, &footer].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_disk_grows() {
        let p = std::env::temp_dir().join(format!("filestar-vhd-{}.vhd", std::process::id()));
        let mut want = vec![0u8; (9 << 20) + 1024];
        want[3000..5000].fill(7);
        std::fs::write(&p, make(&want, true)).unwrap();
        let before = std::fs::metadata(&p).unwrap().len();
        let open = || Img::open(File::options().read(true).write(true).open(&p).unwrap()).unwrap();
        let mut i = open();
        assert_eq!(i.size(), want.len() as u64);
        // unaligned, over a block border, and in the short last block
        for (at, n) in [(4_990usize, 30usize), ((4 << 20) - 700, 5000), (9 << 20, 1024), (100_001, 3)] {
            let d: Vec<u8> = (0..n).map(|x| x as u8 | 1).collect();
            want[at..at + n].copy_from_slice(&d);
            i.seek(SeekFrom::Start(at as u64)).unwrap();
            i.write_all(&d).unwrap();
        }
        // zeros take no room, and nothing goes past the end
        i.seek(SeekFrom::Start(6 << 20)).unwrap();
        i.write_all(&[0; 4096]).unwrap();
        i.seek(SeekFrom::End(-1)).unwrap();
        assert!(i.write_all(&[1, 2]).is_err());
        *want.last_mut().unwrap() = 1;
        assert_eq!(std::fs::metadata(&p).unwrap().len(), before + 3 * ((2 << 20) + 512));
        for mut i in [i.try_clone().unwrap(), open()] {
            let mut got = vec![];
            i.read_to_end(&mut got).unwrap();
            assert!(got == want);
        }
        let _ = std::fs::remove_file(&p);
    }
}
