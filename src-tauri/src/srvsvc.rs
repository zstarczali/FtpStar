//! The share list of an SMB server: NetrShareEnum (srvsvc, opnum 15) over
//! DCE/RPC with the classic NDR transfer syntax.
//!
//! The `smb` crate offers only NDR64, which the macOS SMB server refuses
//! ("ProposedTransferSyntaxesNotSupported"); classic NDR is understood by
//! Windows, Samba and macOS alike. Only building the two requests and reading
//! the replies is here; smb.rs sends them through the srvsvc pipe.

const PTYPE_REQUEST: u8 = 0;
const PTYPE_FAULT: u8 = 3;
const PTYPE_BIND: u8 = 11;
const PTYPE_BIND_ACK: u8 = 12;
const FIRST_AND_LAST: u8 = 0x03;
/// little-endian integers, ASCII, IEEE floats
const DREP: [u8; 4] = [0x10, 0, 0, 0];
const MAX_FRAG: u16 = 4280;

/// srvsvc 4b324fc8-1670-01d3-1278-5a47bf6ee188, version 3.0
const SRVSVC: [u8; 16] = uuid(0x4b324fc8, 0x1670, 0x01d3, [0x12, 0x78, 0x5a, 0x47, 0xbf, 0x6e, 0xe1, 0x88]);
/// NDR 8a885d04-1ceb-11c9-9fe8-08002b104860, version 2
const NDR: [u8; 16] = uuid(0x8a885d04, 0x1ceb, 0x11c9, [0x9f, 0xe8, 0x08, 0x00, 0x2b, 0x10, 0x48, 0x60]);

/// A UUID in its wire form (the first three fields little-endian).
const fn uuid(a: u32, b: u16, c: u16, d: [u8; 8]) -> [u8; 16] {
    let a = a.to_le_bytes();
    let (b, c) = (b.to_le_bytes(), c.to_le_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}

fn header(ptype: u8, body: &[u8], call_id: u32) -> Vec<u8> {
    let mut p = vec![5, 0, ptype, FIRST_AND_LAST];
    p.extend(DREP);
    p.extend(((16 + body.len()) as u16).to_le_bytes()); // fragment length
    p.extend(0u16.to_le_bytes()); // no authentication
    p.extend(call_id.to_le_bytes());
    p.extend(body);
    p
}

/// Bind to srvsvc 3.0 with classic NDR.
pub fn bind() -> Vec<u8> {
    let mut b = vec![];
    b.extend(MAX_FRAG.to_le_bytes()); // max transmit fragment
    b.extend(MAX_FRAG.to_le_bytes()); // max receive fragment
    b.extend(0u32.to_le_bytes()); // new association group
    b.extend([1, 0, 0, 0]); // one presentation context
    b.extend(0u16.to_le_bytes()); // context id
    b.extend([1, 0]); // one transfer syntax
    b.extend(SRVSVC);
    b.extend(3u16.to_le_bytes());
    b.extend(0u16.to_le_bytes());
    b.extend(NDR);
    b.extend(2u32.to_le_bytes());
    header(PTYPE_BIND, &b, 1)
}

fn u16_at(b: &[u8], i: usize) -> Result<u16, String> {
    b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]])).ok_or_else(|| "srvsvc: reply too short".into())
}

fn u32_at(b: &[u8], i: usize) -> Result<u32, String> {
    b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]])).ok_or_else(|| "srvsvc: reply too short".into())
}

fn check_header(b: &[u8], want: u8) -> Result<(), String> {
    if b.len() < 16 || b[0] != 5 {
        return Err("srvsvc: not a DCE/RPC reply".into());
    }
    if b[2] == PTYPE_FAULT {
        return Err(format!("srvsvc: RPC fault 0x{:08x}", u32_at(b, 24).unwrap_or(0)));
    }
    if b[2] != want {
        return Err(format!("srvsvc: unexpected reply type {}", b[2]));
    }
    if b[3] & FIRST_AND_LAST != FIRST_AND_LAST {
        return Err("srvsvc: a reply in several fragments is not supported".into());
    }
    Ok(())
}

/// Checks that the server accepted the presentation context.
pub fn check_bind_ack(b: &[u8]) -> Result<(), String> {
    check_header(b, PTYPE_BIND_ACK)?;
    let sec_len = u16_at(b, 24)? as usize;
    let mut i = 26 + sec_len;
    i = (i + 3) & !3; // align to 4
    let results = *b.get(i).ok_or("srvsvc: reply too short")?;
    if results == 0 {
        return Err("srvsvc: no presentation context result".into());
    }
    match u16_at(b, i + 4)? {
        0 => Ok(()),
        r => Err(format!("srvsvc: bind refused (result {r}, reason {})", u16_at(b, i + 6)?)),
    }
}

/// An NDR conformant varying UTF-16 string, with its terminating zero.
fn put_wstring(out: &mut Vec<u8>, s: &str) {
    let chars: Vec<u16> = s.encode_utf16().chain([0]).collect();
    out.extend((chars.len() as u32).to_le_bytes()); // max count
    out.extend(0u32.to_le_bytes()); // offset
    out.extend((chars.len() as u32).to_le_bytes()); // actual count
    for c in chars {
        out.extend(c.to_le_bytes());
    }
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// NetrShareEnum(\\server, level 1, no length limit, resume from the start).
pub fn share_enum(server: &str) -> Vec<u8> {
    let mut s = vec![];
    s.extend(0x0002_0000u32.to_le_bytes()); // ServerName: unique pointer
    put_wstring(&mut s, &format!("\\\\{server}"));
    s.extend(1u32.to_le_bytes()); // InfoStruct.Level
    s.extend(1u32.to_le_bytes()); // union switch: level 1
    s.extend(0x0002_0004u32.to_le_bytes()); // pointer to SHARE_INFO_1_CONTAINER
    s.extend(0u32.to_le_bytes()); // EntriesRead
    s.extend(0u32.to_le_bytes()); // Buffer: null
    s.extend(u32::MAX.to_le_bytes()); // PreferedMaximumLength
    s.extend(0x0002_0008u32.to_le_bytes()); // ResumeHandle: unique pointer
    s.extend(0u32.to_le_bytes()); // *ResumeHandle
    let mut b = vec![];
    b.extend((s.len() as u32).to_le_bytes()); // allocation hint
    b.extend(0u16.to_le_bytes()); // context id
    b.extend(15u16.to_le_bytes()); // opnum: NetrShareEnum
    b.extend(s);
    header(PTYPE_REQUEST, &b, 2)
}

/// A share from the list: its name and type (STYPE_*).
#[derive(Debug, PartialEq)]
pub struct Share {
    pub name: String,
    pub kind: u32,
}

impl Share {
    /// A folder share for users: not a printer, IPC or an administrative (`$`) one.
    pub fn is_disk(&self) -> bool {
        const SPECIAL: u32 = 0x8000_0000;
        self.kind & 0x0fff_ffff == 0 && self.kind & SPECIAL == 0 && !self.name.ends_with('$')
    }
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl Reader<'_> {
    fn u32(&mut self) -> Result<u32, String> {
        let v = u32_at(self.b, self.i)?;
        self.i += 4;
        Ok(v)
    }

    fn wstring(&mut self) -> Result<String, String> {
        let _max = self.u32()?;
        let _offset = self.u32()?;
        let n = self.u32()? as usize;
        let raw = self.b.get(self.i..self.i + n * 2).ok_or("srvsvc: reply too short")?;
        self.i += n * 2;
        self.i = (self.i + 3) & !3;
        let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        Ok(String::from_utf16_lossy(&units).trim_end_matches('\0').to_string())
    }
}

/// The shares in a NetrShareEnum reply.
pub fn parse_share_enum(b: &[u8]) -> Result<Vec<Share>, String> {
    check_header(b, 2)?; // response
    let mut r = Reader { b, i: 24 };
    let _level = r.u32()?;
    let _switch = r.u32()?;
    if r.u32()? == 0 {
        return Ok(vec![]); // no container
    }
    let count = r.u32()? as usize;
    if r.u32()? == 0 || count == 0 {
        return Ok(vec![]);
    }
    let max = r.u32()? as usize;
    if max < count || count > 10_000 {
        return Err("srvsvc: malformed share list".into());
    }
    let mut fixed = vec![];
    for _ in 0..count {
        fixed.push((r.u32()?, r.u32()?, r.u32()?)); // netname pointer, type, remark pointer
    }
    let mut out = vec![];
    for (name_ptr, kind, remark_ptr) in fixed {
        let name = if name_ptr != 0 { r.wstring()? } else { String::new() };
        if remark_ptr != 0 {
            r.wstring()?;
        }
        out.push(Share { name, kind });
    }
    // the status comes after TotalEntries and the resume handle
    let _total = r.u32()?;
    if r.u32()? != 0 {
        r.u32()?;
    }
    match r.u32()? {
        0 => Ok(out),
        e => Err(format!("srvsvc: NetrShareEnum failed (0x{e:08x})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(stub: &[u8]) -> Vec<u8> {
        let mut b = vec![];
        b.extend((stub.len() as u32).to_le_bytes());
        b.extend([0, 0, 0, 0]); // context id, cancel count, reserved
        b.extend(stub);
        header(2, &b, 2)
    }

    #[test]
    fn writes_the_uuids_and_bind() {
        assert_eq!(&SRVSVC[..4], &[0xc8, 0x4f, 0x32, 0x4b]);
        assert_eq!(&NDR[..6], &[0x04, 0x5d, 0x88, 0x8a, 0xeb, 0x1c]);
        let b = bind();
        assert_eq!(u16_at(&b, 8).unwrap() as usize, b.len());
        assert_eq!(b.len(), 72);
    }

    #[test]
    fn reads_a_bind_ack() {
        // secondary address "\PIPE\srvsvc" (13 bytes), padding, one accepted result
        let mut body = vec![];
        body.extend(MAX_FRAG.to_le_bytes());
        body.extend(MAX_FRAG.to_le_bytes());
        body.extend(0x1234u32.to_le_bytes());
        body.extend(13u16.to_le_bytes());
        body.extend(b"\\PIPE\\srvsvc\0");
        while (16 + body.len()) % 4 != 0 {
            body.push(0);
        }
        body.extend([1, 0, 0, 0]);
        body.extend([0, 0, 0, 0]); // acceptance
        body.extend(NDR);
        body.extend(2u32.to_le_bytes());
        assert!(check_bind_ack(&header(PTYPE_BIND_ACK, &body, 1)).is_ok());
        let n = body.len();
        body[n - 24] = 2; // provider rejection
        assert!(check_bind_ack(&header(PTYPE_BIND_ACK, &body, 1)).is_err());
    }

    #[test]
    fn reads_a_share_list() {
        let mut s = vec![];
        for v in [1u32, 1, 0x20000, 2, 0x20004, 2] {
            s.extend(v.to_le_bytes());
        }
        for v in [0x20008u32, 0, 0x2000c, 0x20010, 0x8000_0003, 0x20014] {
            s.extend(v.to_le_bytes());
        }
        for t in ["Commodore", "", "IPC$", "IPC Service"] {
            put_wstring(&mut s, t);
        }
        for v in [2u32, 0x20018, 0, 0] {
            s.extend(v.to_le_bytes()); // total, resume handle pointer and value, status
        }
        let shares = parse_share_enum(&response(&s)).unwrap();
        assert_eq!(shares, vec![Share { name: "Commodore".into(), kind: 0 }, Share { name: "IPC$".into(), kind: 0x8000_0003 }]);
        assert!(shares[0].is_disk() && !shares[1].is_disk());
    }

    #[test]
    fn reports_a_fault() {
        let mut b = header(PTYPE_FAULT, &[0; 16], 2);
        b[24..28].copy_from_slice(&5u32.to_le_bytes());
        assert!(parse_share_enum(&b).unwrap_err().contains("0x00000005"));
    }
}
