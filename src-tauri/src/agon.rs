//! Agon Light 2 / Console8 over its USB cable: files are sent with YMODEM-1K
//! to a receiver program running on the Agon (`recv`, or envenomator's
//! `ymodem -r`), which the VDP (firmware 2.16+, VDU 23,28,1) hands the files
//! to. The USB port is the ESP32 VDP's CH340 serial port: 115200 8N1, no flow
//! control. Opening it may reset the VDP, so the port stays open for the whole
//! session and DTR / RTS are kept low.
//!
//! The Agon cannot list its SD card over YMODEM: the remote pane shows the
//! files sent in this session. With the VDP's console mode (`VDU 23,0,254,1`
//! or `SET Console 1` on the Agon, lost when the VDP resets) every byte sent is
//! a key press and the eZ80's text comes back: FileStar then types `cd`,
//! `mkdir` and the receiver command itself, and shows the Agon's output.

use crate::settings::{tr, Site};
use crate::xfer::{sort_entries, Entry, Progress, CANCELLED};
use serde::Serialize;
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

pub const SOH: u8 = 0x01;
pub const STX: u8 = 0x02;
pub const EOT: u8 = 0x04;
pub const ACK: u8 = 0x06;
pub const NAK: u8 = 0x15;
pub const CAN: u8 = 0x18;
/// The receiver asks for a block with CRC-16
pub const CRC: u8 = b'C';
/// Ctrl-Z: in console mode it would open the VDP's ZDI debugger, so it is never typed
const CTRL_Z: u8 = 0x1A;
/// The VDP keeps at most 100 characters of a name
pub const MAX_NAME: usize = 100;
const BAUD: u32 = 115_200;

// ───────────────────────────── YMODEM framing ─────────────────────────────

/// CRC-16/XMODEM (polynomial 0x1021, start 0).
pub fn crc16(data: &[u8]) -> u16 {
    let mut c: u16 = 0;
    for &b in data {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x1021 } else { c << 1 };
        }
    }
    c
}

/// One block: SOH (128 bytes) or STX (1024), its number and complement, the
/// data padded with `pad`, the CRC (high byte first).
pub fn block(num: u8, data: &[u8], size: usize, pad: u8) -> Vec<u8> {
    let mut body = data[..data.len().min(size)].to_vec();
    body.resize(size, pad);
    let c = crc16(&body);
    let mut out = Vec::with_capacity(size + 5);
    out.extend_from_slice(&[if size == 128 { SOH } else { STX }, num, 255 - num]);
    out.extend_from_slice(&body);
    out.extend_from_slice(&[(c >> 8) as u8, c as u8]);
    out
}

/// Block 0 of a file: "name\0size " (zero padded by `block`).
pub fn header(name: &str, size: usize) -> Vec<u8> {
    let mut h = name.as_bytes().to_vec();
    h.push(0);
    h.extend_from_slice(size.to_string().as_bytes());
    h.push(b' ');
    h
}

// ───────────────────────────── the line ─────────────────────────────

/// A byte stream to the Agon: the serial port, or a fake one in the tests.
pub trait Link: Send {
    /// What has arrived; 0 when nothing came within a short wait (tens of ms).
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// Drops what has arrived but was not read yet.
    fn clear_input(&mut self) {}
    /// Sets the modem lines (DTR, RTS): they reach the reset of the Agon.
    fn lines(&mut self, _dtr: bool, _rts: bool) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no modem lines"))
    }
}

struct SerialLink(Box<dyn serialport::SerialPort>);

impl Link for SerialLink {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(e),
        }
    }
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut self.0, data)?;
        io::Write::flush(&mut self.0)
    }
    fn clear_input(&mut self) {
        let _ = self.0.clear(serialport::ClearBuffer::Input);
    }
    fn lines(&mut self, dtr: bool, rts: bool) -> io::Result<()> {
        self.0.write_data_terminal_ready(dtr).map_err(io::Error::from)?;
        self.0.write_request_to_send(rts).map_err(io::Error::from)
    }
}

/// How long to wait for what. The tests use shorter times.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// a 'C' counts only after this much silence (not a letter of a message)…
    pub silence: Duration,
    /// …and when nothing follows it within this time
    pub alone: Duration,
    /// waiting for the receiver to start
    pub first: Duration,
    /// waiting for an answer to a block
    pub reply: Duration,
    /// waiting for the 'C' that asks for the data or the next file
    pub next: Duration,
    /// tries per block
    pub retries: u32,
    /// MOS has finished when its prompt came and nothing after it for this long
    pub prompt_quiet: Duration,
    /// a MOS command gives up when nothing comes for this long
    pub command: Duration,
    /// receiving: how often the 'C' that asks for a file is repeated
    pub poll: Duration,
    /// receiving: silence after typing `ymodem -s` before the first 'C'
    pub launch: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            silence: Duration::from_millis(500),
            alone: Duration::from_millis(300),
            first: Duration::from_secs(60),
            reply: Duration::from_secs(5),
            next: Duration::from_secs(10),
            retries: 10,
            prompt_quiet: Duration::from_millis(80),
            command: Duration::from_secs(10),
            poll: Duration::from_secs(3),
            launch: Duration::from_millis(1500),
        }
    }
}

/// Why a batch failed.
#[derive(Debug, PartialEq)]
pub enum Fail {
    /// no receiver asked for a file
    NoReceiver,
    /// the user stopped it
    Cancelled,
    /// the receiver sent CAN
    ReceiverCancelled(String),
    /// a block was not accepted after every try (NAK / CRC errors or no answer)
    Retries(String),
    /// the receiver stopped asking (no 'C' after a block)
    NoAnswer(String),
    /// MOS did not come back to its prompt
    NoPrompt(String),
    /// MOS refused a command (its message)
    Mos(String),
    /// a name MOS cannot take on its command line
    BadName(String),
    /// `ymodem -s` did not start sending
    NoSender,
    /// MOS does not know `sendhex` (it is not in /bin)
    NoSendhex,
    /// what `sendhex` sent is not the file (garbled line, wrong size or CRC)
    Corrupt(String),
    /// a program (or a typed command) runs on the Agon: typing would go to it
    Running,
    Io(String),
}

impl Fail {
    pub fn message(&self, port: &str, receiver: &str, console: bool) -> String {
        match self {
            Fail::Cancelled => CANCELLED.into(),
            Fail::NoReceiver if console => tr(
                &format!("Nem indult el a fogadó az Agonon ({port}). A konzol mód be van kapcsolva az Agonon? (VDU 23,0,254,1 vagy SET Console 1; a VDP újraindulásakor kikapcsol.) Az Agon a parancssornál várjon, és legyen rajta a „{receiver}” program."),
                &format!("No receiver started on the Agon ({port}). Is console mode on on the Agon? (VDU 23,0,254,1 or SET Console 1; it is lost when the VDP resets.) The Agon must be at the command prompt, with the \"{receiver}\" program installed."),
            ),
            Fail::NoReceiver => tr(
                &format!("Nem jelentkezett fogadó ({port}). Indítsd el az Agonon a „{receiver}” parancsot a célmappában, és küldd újra."),
                &format!("No receiver answered ({port}). Start \"{receiver}\" on the Agon in the target folder, then send again."),
            ),
            Fail::ReceiverCancelled(n) => tr(&format!("Az Agon megszakította az átvitelt ({n})."), &format!("The Agon cancelled the transfer ({n}).")),
            Fail::Retries(n) => tr(
                &format!("Az Agon {n} egy blokkját többszöri próbálkozásra sem fogadta el (CRC-hiba vagy nincs válasz). Ellenőrizd a kábelt, és hogy fut-e a fogadó."),
                &format!("The Agon did not accept a block of {n} after every retry (CRC errors or no answer). Check the cable and that the receiver is running."),
            ),
            Fail::NoAnswer(n) => tr(&format!("Az Agon nem válaszol többet ({n})."), &format!("The Agon stopped answering ({n}).")),
            Fail::NoPrompt(c) => tr(
                &format!("Az Agon nem válaszolt a parancsra ({c}): nem jött vissza a MOS parancssora. Be van kapcsolva a konzol mód (VDU 23 0 254 1)? A parancssornál vár az Agon (nem fut rajta program)? A VDP újraindulásakor a konzol mód kikapcsol."),
                &format!("The Agon did not answer the command ({c}): the MOS prompt did not come back. Is console mode on (VDU 23 0 254 1)? Is the Agon at its prompt (no program running)? Console mode is lost when the VDP resets."),
            ),
            Fail::Mos(m) => format!("MOS: {m}"),
            Fail::BadName(n) => tr(
                &format!("Ez a név nem adható át a MOS parancssorának (szóköz, * vagy ? van benne, vagy nem ASCII): {n}"),
                &format!("This name cannot be given on the MOS command line (it has a space, * or ?, or is not ASCII): {n}"),
            ),
            Fail::NoSender => tr(
                "Az Agon nem kezdte el küldeni a fájlt: az ymodem -s nem indult el. Ha nincs fent envenomator ymodem programja (/bin/ymodem.bin), vedd ki az oldal beállításaiban a „Letöltés envenomator ymodem programjával” pipát: akkor a letöltés a sendhex-szel megy.",
                "The Agon did not start sending the file: ymodem -s did not start. If envenomator's ymodem (/bin/ymodem.bin) is not installed, untick \"Download with envenomator's ymodem\" in the site's settings: downloads then use sendhex.",
            ),
            Fail::NoSendhex => tr(
                "A letöltéshez a sendhex program kell az Agonon, és a FileStar nem tudta feltenni (ehhez a fogadó, pl. a recv kell a /bin mappában). Tedd az SD kártyát a gépbe, és az oldal beállításaiban a „Programok mentése az SD kártyára…” gombbal mentsd rá a programokat.",
                "Downloading needs the sendhex program on the Agon, and FileStar could not put it there (that needs the receiver, e.g. recv, in /bin). Put the SD card in the computer and save the programs on it with \"Save the programs to the SD card…\" in the site's settings.",
            ),
            Fail::Corrupt(m) => tr(&format!("A fájl nem jött át épen ({m}). Próbáld újra."), &format!("The file did not arrive intact ({m}). Try again.")),
            Fail::Running => running_message(),
            Fail::Io(e) => tr(&format!("Soros port ({port}): {e}"), &format!("Serial port ({port}): {e}")),
        }
    }
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Io(e.to_string())
    }
}

/// The sending side of one YMODEM batch. Bytes that are not answers of the
/// receiver (the Agon's text, boot messages) go to `log`.
pub struct Sender<'a> {
    link: &'a mut dyn Link,
    t: Timing,
    log: &'a dyn Fn(&[u8]),
    cancel: &'a dyn Fn() -> bool,
    pending: VecDeque<u8>,
}

impl<'a> Sender<'a> {
    pub fn new(link: &'a mut dyn Link, t: Timing, log: &'a dyn Fn(&[u8]), cancel: &'a dyn Fn() -> bool) -> Self {
        Self { link, t, log, cancel, pending: VecDeque::new() }
    }

    /// The next byte, or None at `deadline`.
    fn byte(&mut self, deadline: Instant) -> Result<Option<u8>, Fail> {
        let mut buf = [0u8; 256];
        loop {
            if let Some(b) = self.pending.pop_front() {
                return Ok(Some(b));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let n = self.link.read(&mut buf)?;
            self.pending.extend(&buf[..n]);
        }
    }

    /// Waits for one of `wanted`; the other bytes are logged.
    fn wait_for(&mut self, wanted: &[u8], within: Duration) -> Result<Option<u8>, Fail> {
        let end = Instant::now() + within;
        while let Some(b) = self.byte(end)? {
            if wanted.contains(&b) {
                return Ok(Some(b));
            }
            (self.log)(&[b]);
        }
        Ok(None)
    }

    /// The receiver's first 'C': only on its own, with silence before it and
    /// nothing right after it. A VDP that has just been reset prints boot
    /// messages ("…disableCore1WDT()…") whose 'C' is not a request.
    pub fn wait_start(&mut self, within: Duration) -> Result<(), Fail> {
        let end = Instant::now() + within;
        let mut quiet = Instant::now();
        // in console mode: MOS refused the receiver ("Invalid command") and
        // printed its prompt again: no use waiting
        let mut raw: Vec<u8> = vec![];
        loop {
            if (self.cancel)() {
                return Err(Fail::Cancelled);
            }
            let now = Instant::now();
            if now >= end {
                return Err(Fail::NoReceiver);
            }
            let Some(b) = self.byte(end.min(now + Duration::from_millis(100)))? else {
                if !raw.is_empty() && quiet.elapsed() >= self.t.prompt_quiet {
                    let lines = screen_lines(&raw);
                    if lines.last().is_some_and(|l| prompt_cwd(l).is_some()) && lines.iter().any(|l| l.contains("Invalid command") || l.contains("not found")) {
                        return Err(Fail::NoReceiver);
                    }
                }
                continue;
            };
            raw.push(b);
            if b == CRC && quiet.elapsed() >= self.t.silence {
                match self.byte(Instant::now() + self.t.alone)? {
                    None => return Ok(()),
                    Some(m) => (self.log)(&[b, m]),
                }
            } else {
                (self.log)(&[b]);
            }
            quiet = Instant::now();
        }
    }

    /// Sends a block until it is acknowledged.
    fn send_block(&mut self, data: &[u8], what: &str) -> Result<(), Fail> {
        for _ in 0..self.t.retries {
            self.link.write(data)?;
            match self.wait_for(&[ACK, NAK, CAN], self.t.reply)? {
                Some(ACK) => return Ok(()),
                Some(CAN) => return Err(Fail::ReceiverCancelled(what.into())),
                _ => {} // NAK or no answer: again
            }
        }
        Err(Fail::Retries(what.into()))
    }

    fn want_c(&mut self, what: &str) -> Result<(), Fail> {
        match self.wait_for(&[CRC], self.t.next)? {
            Some(_) => Ok(()),
            None => Err(Fail::NoAnswer(what.into())),
        }
    }

    /// Tells the receiver to stop (between blocks, where it waits for one).
    fn abort(&mut self) {
        let _ = self.link.write(&[CAN; 5]);
    }

    /// One batch: `files` are (name on the Agon, contents). `sent` gets the
    /// number of bytes of each acknowledged block.
    pub fn send_batch(&mut self, files: &[(String, Vec<u8>)], sent: &mut dyn FnMut(u64)) -> Result<(), Fail> {
        self.wait_start(self.t.first)?;
        for (i, (name, data)) in files.iter().enumerate() {
            if i > 0 {
                self.want_c(name)?;
            }
            self.send_block(&block(0, &header(name, data.len()), 128, 0), name)?;
            self.want_c(name)?;
            let mut num: u8 = 1;
            for chunk in data.chunks(1024) {
                if (self.cancel)() {
                    self.abort();
                    return Err(Fail::Cancelled);
                }
                self.send_block(&block(num, chunk, 1024, CTRL_Z), name)?;
                sent(chunk.len() as u64);
                num = num.wrapping_add(1);
            }
            self.send_block(&[EOT], name)?;
        }
        let end = tr("a köteg vége", "the end of the batch");
        self.want_c(&end)?;
        self.send_block(&block(0, &[], 128, 0), &end)
    }

    /// Reads (and logs) for `d`; stops early when cancelled.
    pub fn drain(&mut self, d: Duration) -> Result<(), Fail> {
        let end = Instant::now() + d;
        while Instant::now() < end && !(self.cancel)() {
            if let Some(b) = self.byte(end.min(Instant::now() + Duration::from_millis(100)))? {
                (self.log)(&[b]);
            }
        }
        Ok(())
    }

    /// Reads until nothing comes for `quiet` (at most `max`).
    pub fn settle(&mut self, quiet: Duration, max: Duration) -> Result<(), Fail> {
        let end = Instant::now() + max;
        loop {
            match self.byte(end.min(Instant::now() + quiet))? {
                Some(b) => (self.log)(&[b]),
                None => return Ok(()),
            }
            if Instant::now() >= end {
                return Ok(());
            }
        }
    }

    /// Reads until MOS prints its prompt and nothing comes after it (at most
    /// `max`): a program typed at the prompt has ended.
    pub fn wait_prompt(&mut self, max: Duration) -> Result<(), Fail> {
        let end = Instant::now() + max;
        let mut raw = vec![];
        while Instant::now() < end && !(self.cancel)() {
            match self.byte(end.min(Instant::now() + self.t.prompt_quiet))? {
                Some(b) => {
                    (self.log)(&[b]);
                    raw.push(b);
                }
                None if screen_lines(&raw).last().is_some_and(|l| prompt_cwd(l).is_some()) => return Ok(()),
                None => {}
            }
        }
        Ok(())
    }

    /// Like `settle`, and returns what came.
    pub fn settle_text(&mut self, quiet: Duration, max: Duration) -> Result<Vec<u8>, Fail> {
        let end = Instant::now() + max;
        let mut got = vec![];
        while let Some(b) = self.byte(end.min(Instant::now() + quiet))? {
            (self.log)(&[b]);
            got.push(b);
            if Instant::now() >= end {
                break;
            }
        }
        Ok(got)
    }

    /// A command line typed in console mode (printable ASCII only, then Enter);
    /// waits until the Agon has answered.
    pub fn type_line(&mut self, line: &str, wait: bool) -> Result<(), Fail> {
        self.link.write(&keys(line))?;
        if wait {
            self.settle(Duration::from_millis(400), Duration::from_secs(5))?;
        }
        Ok(())
    }
}

/// What MOS printed for a command (without the echo of the command and the
/// prompt), and the current folder from the prompt.
#[derive(Debug, Default)]
pub struct Reply {
    pub lines: Vec<String>,
    pub cwd: String,
}

impl Reply {
    fn text(&self) -> String {
        self.lines.join(" / ")
    }
}

/// One block read by the receiving side.
enum Got {
    Eot,
    Can,
    Block { num: u8, data: Vec<u8>, ok: bool },
}

impl Sender<'_> {
    /// Types a command at the MOS prompt (console mode) and reads what it
    /// prints until the prompt ("<folder> *") is back and nothing follows.
    pub fn command(&mut self, line: &str) -> Result<Reply, Fail> {
        // what is still coming (the rest of the last answer); the idle line is quiet
        self.settle(self.t.prompt_quiet / 2, Duration::from_secs(2))?;
        self.link.write(&keys(line))?;
        let start = Instant::now();
        let mut last = Instant::now();
        let mut raw = vec![];
        loop {
            if (self.cancel)() {
                return Err(Fail::Cancelled);
            }
            // after the prompt ("/folder *") MOS waits for keys: a short gap is enough
            let gap = if raw.last() == Some(&b'*') { self.t.prompt_quiet.min(Duration::from_millis(15)) } else { self.t.prompt_quiet };
            match self.byte(Instant::now() + gap)? {
                Some(b) => {
                    raw.push(b);
                    (self.log)(&[b]);
                    last = Instant::now();
                }
                None => {
                    let mut lines = screen_lines(&raw);
                    if let Some(cwd) = lines.last().and_then(|l| prompt_cwd(l)) {
                        lines.pop();
                        let typed = line.trim();
                        if !typed.is_empty() {
                            if let Some(i) = lines.iter().position(|l| l.trim_end().ends_with(typed)) {
                                lines.drain(..=i);
                            }
                        }
                        return Ok(Reply { lines, cwd });
                    }
                    if last.elapsed() >= self.t.command || start.elapsed() >= self.t.command * 6 {
                        // a question or a running program: Escape, so the line is free again
                        let _ = self.link.write(&[0x1B]);
                        return Err(Fail::NoPrompt(line.to_string()));
                    }
                }
            }
        }
    }

    /// `cd`, checked against the folder in the prompt.
    pub fn cd(&mut self, path: &str) -> Result<(), Fail> {
        check_arg(path)?;
        let r = self.command(&format!("cd {path}"))?;
        if same_path(&r.cwd, path) {
            return Ok(());
        }
        Err(Fail::Mos(if r.lines.is_empty() { tr(&format!("nem nyitható meg: {path}"), &format!("cannot open {path}")) } else { format!("{} ({path})", r.text()) }))
    }

    /// The entries of a folder (`dir -l` in it).
    /// One command (`dir -l <path>`, no `cd`); if MOS does not list it that
    /// way, `cd` and `dir -l` as before (and its message for a missing folder).
    pub fn dir(&mut self, path: &str) -> Result<Vec<Entry>, Fail> {
        check_arg(path)?;
        let mut r = self.command(&format!("dir -l {path}"))?;
        // (its "Directory:" line must name the folder itself: not a listing of
        // the folder as a pattern, in its parent)
        let listed = r.lines.iter().filter_map(|l| l.trim().strip_prefix("Directory:")).any(|d| same_path(d.trim(), path));
        if !listed {
            self.cd(path)?;
            r = self.command("dir -l")?;
        }
        let mut v: Vec<Entry> = r.lines.iter().filter_map(|l| parse_dir_line(l)).collect();
        sort_entries(&mut v);
        Ok(v)
    }

    /// Reads one block (or EOT / CAN) as a YMODEM receiver; other bytes are logged.
    fn read_block(&mut self, within: Duration) -> Result<Option<Got>, Fail> {
        let end = Instant::now() + within;
        loop {
            let Some(b) = self.byte(end)? else { return Ok(None) };
            let n = match b {
                SOH => 128,
                STX => 1024,
                EOT => return Ok(Some(Got::Eot)),
                CAN => return Ok(Some(Got::Can)),
                _ => {
                    (self.log)(&[b]);
                    continue;
                }
            };
            let mut blk = Vec::with_capacity(n + 4);
            while blk.len() < n + 4 {
                match self.byte(Instant::now() + Duration::from_millis(1000))? {
                    Some(x) => blk.push(x),
                    None => return Ok(Some(Got::Block { num: 0, data: vec![], ok: false })),
                }
            }
            let ok = blk[1] == 255 - blk[0] && crc16(&blk[2..]) == 0;
            return Ok(Some(Got::Block { num: blk[0], data: blk[2..2 + n].to_vec(), ok }));
        }
    }

    /// Receives a YMODEM batch (the Agon sends with `ymodem -s`): `size` gets
    /// each file's size, `got` the bytes as they come.
    pub fn receive_batch(&mut self, size: &mut dyn FnMut(u64), got: &mut dyn FnMut(u64)) -> Result<Vec<(String, Vec<u8>)>, Fail> {
        let mut files = vec![];
        let mut first = true;
        loop {
            // block 0: name and size, or the empty one at the end
            let end = Instant::now() + if first { self.t.first } else { self.t.next };
            let head = loop {
                if (self.cancel)() {
                    self.abort();
                    return Err(Fail::Cancelled);
                }
                if Instant::now() >= end {
                    return Err(if first { Fail::NoSender } else { Fail::NoAnswer(tr("a következő fájl", "the next file")) });
                }
                // one 'C' at a time: a second one waiting in the VDP would be read as an answer
                self.link.write(&[CRC])?;
                match self.read_block(self.t.poll)? {
                    Some(Got::Block { num: 0, data, ok: true }) => break data,
                    Some(Got::Block { .. }) => self.link.write(&[NAK])?,
                    Some(Got::Can) => return Err(Fail::ReceiverCancelled(tr("küldés", "sending"))),
                    Some(Got::Eot) => self.link.write(&[ACK])?,
                    None => {}
                }
            };
            first = false;
            self.link.write(&[ACK])?;
            if head[0] == 0 {
                return Ok(files);
            }
            let z = head.iter().position(|&c| c == 0).unwrap_or(head.len());
            let name = String::from_utf8_lossy(&head[..z]).into_owned();
            let len: u64 = head.get(z + 1..).unwrap_or(&[]).iter().take_while(|c| c.is_ascii_digit()).fold(0, |a, &c| a * 10 + (c - b'0') as u64);
            size(len);
            self.link.write(&[CRC])?;
            let mut data: Vec<u8> = vec![];
            let mut expect: u8 = 1;
            let mut errors = 0;
            loop {
                if (self.cancel)() {
                    self.abort();
                    return Err(Fail::Cancelled);
                }
                match self.read_block(self.t.reply)? {
                    Some(Got::Eot) => {
                        self.link.write(&[ACK])?;
                        break;
                    }
                    Some(Got::Can) => return Err(Fail::ReceiverCancelled(name)),
                    Some(Got::Block { num, data: d, ok: true }) if num == expect => {
                        let take = d.len().min((len as usize).saturating_sub(data.len()));
                        data.extend_from_slice(&d[..take]);
                        got(take as u64);
                        self.link.write(&[ACK])?;
                        expect = expect.wrapping_add(1);
                        errors = 0;
                    }
                    // block 0 again: the VDP took a stray byte for no answer; it has our ACK by now
                    Some(Got::Block { num: 0, ok: true, .. }) if expect == 1 => {}
                    // our ACK was lost: the same block again
                    Some(Got::Block { num, ok: true, .. }) if num == expect.wrapping_sub(1) => self.link.write(&[ACK])?,
                    _ => {
                        errors += 1;
                        if errors > self.t.retries {
                            self.abort();
                            return Err(Fail::Retries(name));
                        }
                        self.link.write(&[NAK])?;
                    }
                }
            }
            files.push((name, data));
        }
    }
}

impl Sender<'_> {
    /// Gets a file with the Agon's `sendhex` (console mode): it is started at
    /// the prompt, reads the name as key presses, then prints
    /// `#SENDHEX <size>`, the bytes in hex (32 a line), `#END <CRC-32>` (or
    /// `#ERR <message>`), and MOS prints its prompt again.
    /// Also says whether it is FileStar's own (it names the file before
    /// `#SENDHEX` and keeps the screen off meanwhile); an older one draws the
    /// hex lines on the Agon's screen, which is slow.
    pub fn sendhex(&mut self, path: &str, size: &mut dyn FnMut(u64), got: &mut dyn FnMut(u64)) -> Result<(Vec<u8>, bool), Fail> {
        if path.is_empty() || path.bytes().any(|b| !(0x20..0x7F).contains(&b)) {
            return Err(Fail::BadName(path.to_string()));
        }
        self.settle(self.t.prompt_quiet, Duration::from_secs(2))?;
        self.link.write(&keys("sendhex"))?;
        self.sendhex_started()?;
        self.link.write(&keys(path))?;

        let mut data = vec![];
        let mut want: Option<u64> = None;
        let mut line: Vec<u8> = vec![];
        let mut last = Instant::now();
        let mut current = false;
        let crc = loop {
            if (self.cancel)() {
                // it does not read keys while it sends: let it finish
                self.settle(Duration::from_millis(500), Duration::from_secs(60))?;
                return Err(Fail::Cancelled);
            }
            let Some(b) = self.byte(Instant::now() + Duration::from_millis(100))? else {
                if last.elapsed() >= self.t.command {
                    let _ = self.link.write(&[0x1B]);
                    return Err(match want {
                        None => Fail::NoPrompt(format!("sendhex {path}")),
                        Some(_) => Fail::Corrupt(tr("az Agon abbahagyta a küldést", "the Agon stopped sending")),
                    });
                }
                continue;
            };
            last = Instant::now();
            if b != b'\r' && b != b'\n' {
                line.push(b);
                continue;
            }
            // only the printable characters: the VDU stream has control codes too
            let text: String = line.drain(..).filter(|b| (0x20..0x7F).contains(b)).map(|b| b as char).collect();
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            if let Some(n) = want.is_none().then(|| text.strip_prefix("#SENDHEX ")).flatten() {
                (self.log)(format!("{text}\r\n").as_bytes());
                let n: u64 = n.trim().parse().map_err(|_| Fail::Corrupt(text.to_string()))?;
                want = Some(n);
                size(n);
            } else if let Some(m) = text.strip_prefix("#ERR") {
                (self.log)(format!("{text}\r\n").as_bytes());
                self.settle(Duration::from_millis(300), Duration::from_secs(5))?;
                return Err(Fail::Mos(m.trim().to_string()));
            } else if let Some(c) = text.strip_prefix("#END ").filter(|_| want.is_some()) {
                (self.log)(format!("{text}\r\n").as_bytes());
                break u32::from_str_radix(c.trim(), 16).map_err(|_| Fail::Corrupt(text.to_string()))?;
            } else if want.is_some() {
                let bytes = unhex(text).ok_or_else(|| Fail::Corrupt(tr(&format!("hibás sor: {text}"), &format!("bad line: {text}"))))?;
                got(bytes.len() as u64);
                data.extend(bytes);
            } else {
                current |= text.starts_with("sendhex: ");
                (self.log)(format!("{text}\r\n").as_bytes());
            }
        };
        // MOS prints its prompt
        self.settle(Duration::from_millis(300), Duration::from_secs(5))?;
        let want = want.unwrap_or(0);
        if data.len() as u64 != want {
            return Err(Fail::Corrupt(tr(&format!("{} bájt jött {want} helyett", data.len()), &format!("{} bytes came instead of {want}", data.len()))));
        }
        if crc32(&data) != crc {
            return Err(Fail::Corrupt(tr("CRC-hiba", "CRC error")));
        }
        Ok((data, current))
    }

    /// Waits until `sendhex` runs: it reads the key presses from its start on,
    /// so the name may be typed only then. Once loaded it sets its colours
    /// (control bytes after the echo of the command); MOS without it says
    /// "Invalid command" and prints its prompt.
    fn sendhex_started(&mut self) -> Result<(), Fail> {
        let start = Instant::now();
        let mut raw = vec![];
        let mut echoed: Option<Instant> = None;
        loop {
            if let Some(b) = self.byte(Instant::now() + self.t.prompt_quiet)? {
                (self.log)(&[b]);
                raw.push(b);
                continue;
            }
            let lines = screen_lines(&raw);
            if lines.last().and_then(|l| prompt_cwd(l)).is_some() {
                let said: Vec<&String> = lines.iter().filter(|l| !l.trim().ends_with("sendhex") && prompt_cwd(l).is_none()).collect();
                if said.is_empty() || said.iter().any(|l| l.contains("Invalid command") || l.contains("not found")) {
                    return Err(Fail::NoSendhex);
                }
                return Err(Fail::Mos(said.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" / ")));
            }
            // the echo of the command (control codes may be among its letters)
            let shown: Vec<(usize, u8)> = raw.iter().copied().enumerate().filter(|&(_, b)| b >= 0x20 || b == b'\r' || b == b'\n').collect();
            let end_of_echo = shown
                .windows(8)
                .find(|w| w.iter().take(7).map(|&(_, b)| b).eq(b"sendhex".iter().copied()) && (w[7].1 == b'\r' || w[7].1 == b'\n'))
                .map(|w| w[7].0 + 1);
            if let Some(i) = end_of_echo {
                if raw[i..].iter().any(|&b| b < 0x20 && b != b'\r' && b != b'\n') {
                    // its first output: give it a moment to get to reading keys
                    std::thread::sleep(Duration::from_millis(100));
                    return Ok(());
                }
                let at = *echoed.get_or_insert_with(Instant::now);
                if at.elapsed() >= self.t.launch * 2 {
                    return Ok(()); // no sign of it, but no prompt either: it runs
                }
            }
            if start.elapsed() >= self.t.command {
                return Err(Fail::NoPrompt("sendhex".into()));
            }
        }
    }
}

/// Bytes of a line of hex digits.
fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// The CRC-32 of zlib (polynomial $EDB88320).
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

// ───────────────────────────── MOS text ─────────────────────────────

/// The lines of what MOS printed: control codes (VDU 17 colours…) removed,
/// "\r\n" and "\n\r" both end a line, empty lines dropped.
pub fn screen_lines(raw: &[u8]) -> Vec<String> {
    let text: String = raw.iter().filter(|&&b| b == b'\t' || b == b'\r' || b == b'\n' || (0x20..0x7F).contains(&b)).map(|&b| b as char).collect();
    text.split(['\r', '\n']).filter(|l| !l.trim().is_empty()).map(|l| l.to_string()).collect()
}

/// The folder of a MOS prompt line ("/lz80n/examples *", maybe "A:/… *").
pub fn prompt_cwd(line: &str) -> Option<String> {
    let p = line.trim_end().strip_suffix('*')?.trim();
    let p = match p.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => &p[2..],
        _ => p,
    };
    p.starts_with('/').then(|| p.to_string())
}

/// FAT paths: the case does not matter, nor a trailing slash.
fn same_path(a: &str, b: &str) -> bool {
    let n = |s: &str| {
        let t = s.trim().trim_end_matches('/').to_lowercase();
        if t.is_empty() { "/".to_string() } else { t }
    };
    n(a) == n(b)
}

/// A name MOS can take as one word of its command line.
fn check_arg(path: &str) -> Result<(), Fail> {
    if path.is_empty() || path.bytes().any(|b| !(0x21..0x7F).contains(&b) || b == b'*' || b == b'?') {
        return Err(Fail::BadName(path.to_string()));
    }
    Ok(())
}

/// One line of `dir -l`: "2026/12/14<TAB>20:21 D          0 assets" (a
/// folder) or "2026/12/14<TAB>20:21         2055 banks.lz80n".
pub fn parse_dir_line(l: &str) -> Option<Entry> {
    let (date, rest) = l.trim_start().split_once('\t')?;
    let date = date.trim();
    if date.len() != 10 || !date.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'/' } else { b.is_ascii_digit() }) {
        return None;
    }
    // a file without a real time stamp shows "1980/01/00": kept, without a time
    let d = chrono::NaiveDate::parse_from_str(date, "%Y/%m/%d").ok();
    let rest = rest.trim_start();
    let (time, mut rest) = rest.split_at(rest.find(' ')?);
    let tm = chrono::NaiveTime::parse_from_str(time, "%H:%M").ok()?;
    let mut dir = false;
    // attribute letters ("D"), then the size, one space, the name
    let size = loop {
        rest = rest.trim_start();
        let (word, after) = rest.split_at(rest.find(' ')?);
        if word.bytes().all(|b| b.is_ascii_digit()) {
            rest = &after[1..];
            break word.parse::<u64>().ok()?;
        }
        if !word.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        dir |= word.contains('D');
        rest = after;
    };
    let name = rest.trim_end();
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    use chrono::TimeZone;
    let mtime = d.and_then(|d| chrono::Local.from_local_datetime(&d.and_time(tm)).earliest()).map(|t| t.timestamp());
    Some(Entry { name: name.to_string(), dir, size: if dir { 0 } else { size }, mtime, perms: None, link: false })
}

/// The key presses of a command line: printable ASCII and Enter (never Ctrl-Z).
pub fn keys(line: &str) -> Vec<u8> {
    let mut v: Vec<u8> = line.bytes().filter(|b| (0x20..0x7F).contains(b)).collect();
    v.push(b'\r');
    debug_assert!(!v.contains(&CTRL_Z));
    v
}

// ───────────────────────────── console text ─────────────────────────────

/// The Agon's text (console mode, boot messages), printable characters only.
pub struct Log {
    text: Mutex<String>,
    app: Option<tauri::AppHandle>,
    session: String,
    cr: AtomicBool,
}

#[derive(Serialize, Clone)]
struct LogEvent<'a> {
    session: &'a str,
    text: &'a str,
}

const LOG_MAX: usize = 64 * 1024;

impl Log {
    pub fn new(app: Option<tauri::AppHandle>, session: String) -> Self {
        Self { text: Mutex::new(String::new()), app, session, cr: AtomicBool::new(false) }
    }

    /// Printable text of raw bytes (the VDU stream has control codes too).
    fn printable(&self, data: &[u8]) -> String {
        let mut s = String::new();
        for &b in data {
            let after_cr = self.cr.swap(b == b'\r', Ordering::Relaxed);
            match b {
                b'\r' => s.push('\n'),
                b'\n' if after_cr => {}
                b'\n' => s.push('\n'),
                0x20..=0x7E => s.push(b as char),
                _ => {}
            }
        }
        s
    }

    pub fn push(&self, data: &[u8]) {
        self.push_text(&self.printable(data));
    }

    pub fn push_text(&self, s: &str) {
        if s.is_empty() {
            return;
        }
        {
            let mut t = self.text.lock().unwrap();
            t.push_str(s);
            if t.len() > LOG_MAX {
                let cut = t.len() - LOG_MAX / 2;
                let cut = (cut..t.len()).find(|&i| t.is_char_boundary(i)).unwrap_or(t.len());
                t.drain(..cut);
            }
        }
        if let Some(app) = &self.app {
            use tauri::Emitter;
            let _ = app.emit("agon-log", LogEvent { session: &self.session, text: s });
        }
    }

    pub fn text(&self) -> String {
        self.text.lock().unwrap().clone()
    }

    /// Tells the window whether a program runs on the Agon (`agon-state`).
    pub fn state(&self, running: bool) {
        if let Some(app) = &self.app {
            use tauri::Emitter;
            let _ = app.emit("agon-state", StateEvent { session: &self.session, running });
        }
    }
}

#[derive(Serialize, Clone)]
struct StateEvent<'a> {
    session: &'a str,
    running: bool,
}

// ───────────────────────────── ports ─────────────────────────────

#[derive(Serialize, Clone, Debug)]
pub struct PortInfo {
    pub name: String,
    /// "USB serial (CH340)"…
    pub label: String,
    /// looks like the Agon's CH340
    pub likely: bool,
}

fn likely_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("usbserial") || n.contains("wchusbserial") || n.contains("ttyusb")
}

/// The serial ports, the Agon-like ones (CH340, usbserial) first.
pub fn ports() -> Vec<PortInfo> {
    let mut out: Vec<PortInfo> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        // macOS lists every port twice: the cu.* one is for calling out
        .filter(|p| !(cfg!(target_os = "macos") && p.port_name.starts_with("/dev/tty.")))
        .map(|p| {
            let (label, ch340) = match &p.port_type {
                serialport::SerialPortType::UsbPort(u) => {
                    let what = u.product.clone().or_else(|| u.manufacturer.clone()).unwrap_or_else(|| "USB".into());
                    (format!("{what} ({:04x}:{:04x})", u.vid, u.pid), u.vid == 0x1a86)
                }
                serialport::SerialPortType::BluetoothPort => ("Bluetooth".into(), false),
                serialport::SerialPortType::PciPort => ("PCI".into(), false),
                serialport::SerialPortType::Unknown => (String::new(), false),
            };
            let likely = ch340 || likely_name(&p.port_name);
            PortInfo { name: p.port_name, label, likely }
        })
        .collect();
    out.sort_by(|a, b| b.likely.cmp(&a.likely).then_with(|| a.name.cmp(&b.name)));
    out
}

/// The port of the site, or the only Agon-like one.
fn pick_port(site: &Site) -> Result<String, String> {
    let set = site.agon_port.trim();
    if !set.is_empty() {
        return Ok(set.to_string());
    }
    let found: Vec<String> = ports().into_iter().filter(|p| p.likely).map(|p| p.name).collect();
    match found.len() {
        1 => Ok(found[0].clone()),
        0 => Err(tr(
            "Nem található az Agon soros portja. Csatlakoztasd az USB-kábelt (a VDP-hez tartozó USB-C aljzatba), és válaszd ki a portot az Oldalkezelőben.",
            "The Agon's serial port was not found. Plug in the USB cable (the VDP's USB-C socket) and pick the port in the Site Manager.",
        )),
        _ => Err(tr(&format!("Több soros port is lehet az Agoné ({}): válaszd ki az Oldalkezelőben.", found.join(", ")), &format!("Several serial ports could be the Agon ({}): pick one in the Site Manager.", found.join(", ")))),
    }
}

fn busy_message(name: &str, who: &str) -> String {
    tr(
        &format!("A soros portot ({name}) egy másik program használja{who}: zárd be (terminál, agon_bridge.py, másik küldő), és kapcsolódj újra. A FileStar nem nyitja meg, mert a megnyitás újraindíthatja az Agon VDP-jét."),
        &format!("Another program holds the serial port ({name}){who}: close it (a terminal, agon_bridge.py, another sender) and connect again. FileStar does not open it, because opening it may reset the Agon's VDP."),
    )
}

/// The programs that have the port open, from `lsof -F pc` output ("p123", "cpython3").
pub fn lsof_holders(out: &str, own: u32) -> Vec<String> {
    let mut v = vec![];
    let mut pid = 0u32;
    for l in out.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p.trim().parse().unwrap_or(0);
        } else if let Some(c) = l.strip_prefix('c') {
            if pid != 0 && pid != own {
                v.push(format!("{} (PID {pid})", c.trim()));
            }
        }
    }
    v.dedup();
    v
}

/// Who holds the port, if anyone: a program that opened it without locking
/// it (pyserial does not) would otherwise share it with FileStar.
#[cfg(unix)]
fn holders(name: &str) -> Vec<String> {
    for lsof in ["lsof", "/usr/sbin/lsof", "/usr/bin/lsof"] {
        if let Ok(o) = std::process::Command::new(lsof).args(["-F", "pc", "--", name]).output() {
            return lsof_holders(&String::from_utf8_lossy(&o.stdout), std::process::id());
        }
    }
    vec![]
}

#[cfg(not(unix))]
fn holders(_name: &str) -> Vec<String> {
    vec![] // Windows refuses a second opener itself (access denied)
}

fn open_port(name: &str) -> Result<SerialLink, String> {
    let who = holders(name);
    if !who.is_empty() {
        return Err(busy_message(name, &format!(" ({})", who.join(", "))));
    }
    let port = serialport::new(name, BAUD)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .flow_control(serialport::FlowControl::None)
        .timeout(Duration::from_millis(30))
        // not dtr_on_open(false): see below, RTS has to go low first
        .preserve_dtr_on_open()
        .open()
        .map_err(|e| {
            let m = e.to_string().to_lowercase();
            // EBUSY (another opener locked it) is reported as NoDevice too; Windows says "access denied"
            if m.contains("busy") || m.contains("denied") || m.contains("in use") {
                busy_message(name, &format!(" ({e})"))
            } else if e.kind() == serialport::ErrorKind::NoDevice || matches!(e.kind(), serialport::ErrorKind::Io(io::ErrorKind::NotFound)) {
                tr(&format!("A soros port nem érhető el: {name} ({e}). Be van dugva az Agon USB-kábele?"), &format!("The serial port is not available: {name} ({e}). Is the Agon's USB cable plugged in?"))
            } else {
                format!("{name}: {e}")
            }
        })?;
    let mut link = SerialLink(port);
    // macOS and Linux raise DTR and RTS together on open, which does not reset
    // the Agon; RTS high with DTR low does (see RESET). So RTS goes low first.
    let _ = link.0.write_request_to_send(false);
    let _ = link.0.write_data_terminal_ready(false);
    Ok(link)
}

/// The line of a session whose port a newer session of this FileStar took.
struct Taken;

impl Link for Taken {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other(taken_message()))
    }
    fn write(&mut self, _data: &[u8]) -> io::Result<()> {
        Err(io::Error::other(taken_message()))
    }
}

fn taken_message() -> String {
    tr(
        "a soros portot egy másik FileStar-fül vette át; kapcsolódj újra",
        "another FileStar tab took the serial port; connect again",
    )
}

type Line = Arc<Mutex<Box<dyn Link>>>;

/// The ports this FileStar has open, by name. The port is opened exclusively,
/// so a second session on it (another tab, a stale one) could not open it.
static OPEN: Mutex<Vec<(String, Weak<Mutex<Box<dyn Link>>>)>> = Mutex::new(vec![]);

/// Closes the port `name` if a session of this FileStar still has it: the
/// newer connection wins, the older session's operations then fail.
fn take_over(name: &str) -> Result<(), String> {
    let old: Vec<Line> = {
        let mut open = OPEN.lock().unwrap();
        open.retain(|(_, w)| w.strong_count() > 0);
        open.iter().filter(|(n, _)| n == name).filter_map(|(_, w)| w.upgrade()).collect()
    };
    for line in old {
        // a transfer or command holds the line until it ends
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            match line.try_lock() {
                Ok(mut l) => {
                    *l = Box::new(Taken); // drops the serial port: it is closed now
                    break;
                }
                Err(std::sync::TryLockError::Poisoned(p)) => {
                    *p.into_inner() = Box::new(Taken);
                    break;
                }
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(tr(
                        &format!("A soros portot ({name}) egy másik FileStar-fül használja, és éppen átvitel fut rajta. Várd meg, vagy bontsd azt a kapcsolatot."),
                        &format!("Another FileStar tab uses the serial port ({name}) and a transfer is running on it. Wait for it, or disconnect that tab."),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn register(name: &str, line: &Line) {
    let mut open = OPEN.lock().unwrap();
    open.retain(|(n, w)| w.strong_count() > 0 && n != name);
    open.push((name.to_string(), Arc::downgrade(line)));
}

// ───────────────────────────── the connection ─────────────────────────────

/// After opening the port, what a reset VDP prints is thrown away until then.
const BOOT_TIME: Duration = Duration::from_secs(3);

/// The settings of an Agon site.
#[derive(Clone, Debug)]
pub struct Config {
    pub port: String,
    /// the target folder ("/" when none is set)
    pub home: String,
    /// "recv", "ymodem -r"…
    pub receiver: String,
    /// the VDP's console mode is on: FileStar types MOS commands and reads their answers
    pub console: bool,
    /// `ymodem -s` is installed: files can be downloaded
    pub ymodem_send: bool,
}

/// Whether a program (or a command typed in the Console window) runs on the
/// Agon: until MOS prints its prompt again, FileStar types nothing itself.
#[derive(Default)]
struct Busy {
    running: AtomicBool,
    /// the end of the text since it started (the prompt is looked for in it)
    tail: Mutex<String>,
}

impl Busy {
    fn start(&self) {
        self.tail.lock().unwrap().clear();
        self.running.store(true, Ordering::SeqCst);
    }

    /// Takes text the Agon printed; true when it was the prompt that ends the run.
    fn saw(&self, data: &[u8]) -> bool {
        if !self.running.load(Ordering::SeqCst) {
            return false;
        }
        let mut t = self.tail.lock().unwrap();
        t.extend(data.iter().filter(|&&b| b == b'\r' || b == b'\n' || (0x20..0x7F).contains(&b)).map(|&b| b as char));
        if t.len() > 512 {
            let cut = t.len() - 256;
            t.drain(..cut);
        }
        let back = screen_lines(t.as_bytes()).last().is_some_and(|l| prompt_cwd(l).is_some());
        if back {
            self.running.store(false, Ordering::SeqCst);
        }
        back
    }
}

fn running_message() -> String {
    tr(
        "Program fut az Agonon (vagy még nem ért véget egy begépelt parancs), ezért a FileStar most nem gépel parancsot: amit beírna, a program kapná meg. Lépj ki a programból (a Konzol ablakban az Escape sokszor elég), vagy indítsd újra az Agont (Konzol → Újraindítás).",
        "A program is running on the Agon (or a typed command has not finished), so FileStar types no command now: the program would get it. Quit the program (Escape in the Console window often does it), or reset the Agon (Console → Reset).",
    )
}

pub struct Agon {
    link: Line,
    /// (the receiver and the download program change with the site's settings)
    cfg: Mutex<Config>,
    opened: Arc<Mutex<Instant>>,
    busy: Arc<Busy>,
    /// without console mode: the files sent in this session (full path, size, time)
    sent: Mutex<Vec<(String, u64, i64)>>,
    /// without console mode: the folders "made" in this session
    dirs: Mutex<Vec<String>>,
    log: Arc<Log>,
    stop: Arc<AtomicBool>,
    /// an old sendhex was replaced (or tried) in this session
    sendhex_updated: AtomicBool,
    pub timing: Timing,
}

/// A file to send: on this computer (already read) and its path on the Agon.
pub struct Outgoing {
    pub remote: String,
    pub data: Vec<u8>,
}

/// The name in block 0: the path under `base` (the receiver runs there), or
/// the full path when it is outside.
pub fn agon_name(base: &str, remote: &str) -> String {
    let h = base.trim_end_matches('/');
    match remote.strip_prefix(h).and_then(|r| r.strip_prefix('/')) {
        Some(rel) if !rel.is_empty() => rel.to_string(),
        _ => remote.to_string(),
    }
}

fn parent(path: &str) -> String {
    let p = path.trim_end_matches('/');
    match p.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => p[..i].to_string(),
    }
}

fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// The deepest folder that holds every path.
pub fn common_dir(paths: &[&str]) -> String {
    let mut common: Option<Vec<&str>> = None;
    for p in paths {
        let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
        let dir = &parts[..parts.len().saturating_sub(1)];
        common = Some(match common {
            None => dir.to_vec(),
            Some(c) => c.iter().zip(dir).take_while(|(a, b)| a == b).map(|(a, _)| *a).collect(),
        });
    }
    format!("/{}", common.unwrap_or_default().join("/"))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The modem lines for a reset (DTR, RTS, then the wait in ms), in order.
/// Measured on an Agon Light 2: RTS restarts the whole machine (the VDP's
/// boot text, then MOS runs autoexec.txt and prints its prompt by itself);
/// DTR alone does nothing. RTS resets only while DTR is low, so `open_port`
/// lowers RTS before DTR.
const RESET: &[(bool, bool, u64)] = &[(false, true, 100), (false, false, 0)];

/// MOS 3 commands (and their aliases): a program named like one is not run by its name.
const MOS_COMMANDS: &[&str] = &[
    "cat", "cd", "cdir", "cls", "copy", "cp", "credits", "del", "delete", "dir", "disc", "do", "echo", "erase", "exec", "help", "hotkey", "if", "ifthere", "jmp", "load", "ls", "mem",
    "mkdir", "mount", "move", "mv", "obey", "printf", "rename", "rm", "run", "save", "set", "setcode", "seteval", "setmacro", "setnumber", "setstring", "show", "time", "try", "type", "unset",
    "vdu", "vdp",
];

/// The command lines that start the program `path` from its folder: its
/// name without ".bin" and the arguments (MOS 3.0.2 runs ./<name>.bin, or
/// /bin/<name>.bin). Typed with ".bin" it is not run ("sh.bin" does
/// nothing, "./x.bin" is taken for an abbreviation of a command), and
/// "run <file>" is refused. A name MOS would take for one of its commands
/// is loaded and run instead (then without arguments: RUN takes an address).
fn run_lines(path: &str, args: &str) -> Vec<String> {
    let file = base_name(path);
    let stem = file.strip_suffix(".bin").or_else(|| file.strip_suffix(".BIN")).unwrap_or(file);
    if stem.contains('.') || MOS_COMMANDS.contains(&stem.to_lowercase().as_str()) || stem.len() == file.len() {
        return vec![format!("load {file}"), "run".into()];
    }
    vec![if args.is_empty() { stem.to_string() } else { format!("{stem} {args}") }]
}

fn no_console_after_reset() -> String {
    tr(
        "Az Agon újraindult, de nem válaszol: a konzol mód kikapcsolt. Kapcsold be az Agonon (VDU 23 0 254 1), vagy tedd ezt a sort az autoexec.txt-be, hogy újraindítás után is bekapcsoljon.",
        "The Agon restarted but does not answer: console mode is off now. Switch it on on the Agon (VDU 23 0 254 1), or put that line in autoexec.txt so it comes back after every reset.",
    )
}

/// Without console mode: what cannot be done, and how to get it.
pub fn send_only() -> String {
    tr(
        "Konzol mód nélkül az Agon csak fogad: a fájlok küldhetők rá, de a mappái nem listázhatók, és a fájlok nem nevezhetők át, nem törölhetők innen. A mappanézethez kapcsold be a konzol módot az Agonon (írd be: VDU 23 0 254 1, vagy tedd az autoexec.txt-be), és az oldal beállításaiban is.",
        "Without console mode the Agon only receives: files can be sent to it, but its folders cannot be listed and files cannot be renamed or deleted from here. For the folder view, switch console mode on on the Agon (type VDU 23 0 254 1, or put it in autoexec.txt) and in the site's settings.",
    )
}

fn no_download() -> String {
    tr(
        "A letöltéshez konzol mód kell: kapcsold be az Agonon (VDU 23 0 254 1, vagy az autoexec.txt-ben) és az oldal beállításaiban is. Az Agonon a /bin/sendhex.bin program küldi a fájlokat.",
        "Downloading needs console mode: switch it on on the Agon (VDU 23 0 254 1, or in autoexec.txt) and in the site's settings. On the Agon the /bin/sendhex.bin program sends the files.",
    )
}

impl Agon {
    /// Opens the port and keeps reading it in the background (the console text).
    pub async fn open(site: &Site, app: Option<tauri::AppHandle>, session: String) -> Result<(Self, String), String> {
        let port = pick_port(site)?;
        let p = port.clone();
        let link = tokio::task::spawn_blocking(move || {
            take_over(&p)?;
            open_port(&p)
        })
        .await
        .map_err(|e| e.to_string())??;
        let set = match site.remote_dir.trim().trim_end_matches('/') {
            "" => None,
            d if d.starts_with('/') => Some(d.to_string()),
            d => Some(format!("/{d}")),
        };
        let receiver = match site.agon_receiver.trim() {
            "" => "recv".to_string(),
            r => r.to_string(),
        };
        let cfg = Config { port, home: set.clone().unwrap_or_else(|| "/".into()), receiver, console: site.agon_console, ymodem_send: site.agon_ymodem_send };
        let port = cfg.port.clone();
        let a = Self::with_link(Box::new(link), cfg, Arc::new(Log::new(app, session)));
        register(&port, &a.link);
        a.log.push_text(&tr(&format!("[FileStar] {port} megnyitva, 115200 8N1\n"), &format!("[FileStar] {port} open, 115200 8N1\n")));
        // no target folder: the root (not the folder MOS happens to be in,
        // which an earlier session may have left anywhere)
        let home = a.cfg().home;
        Ok((a, home))
    }

    pub fn with_link(link: Box<dyn Link>, cfg: Config, log: Arc<Log>) -> Self {
        let a = Self {
            link: Arc::new(Mutex::new(link)),
            cfg: Mutex::new(cfg),
            opened: Arc::new(Mutex::new(Instant::now())),
            busy: Arc::new(Busy::default()),
            sent: Mutex::new(vec![]),
            dirs: Mutex::new(vec![]),
            log,
            stop: Arc::new(AtomicBool::new(false)),
            sendhex_updated: AtomicBool::new(false),
            timing: Timing::default(),
        };
        a.monitor();
        a
    }

    fn cfg(&self) -> Config {
        self.cfg.lock().unwrap().clone()
    }

    /// The site's settings changed while connected: the receiver and the
    /// download program take effect at once. Console mode and the port need a
    /// new connection: returns whether one is needed.
    pub fn update(&self, site: &Site) -> bool {
        let mut c = self.cfg.lock().unwrap();
        let receiver = site.agon_receiver.trim();
        c.receiver = if receiver.is_empty() { "recv".into() } else { receiver.to_string() };
        c.ymodem_send = site.agon_ymodem_send;
        let port = site.agon_port.trim();
        site.agon_console != c.console || (!port.is_empty() && port != c.port)
    }

    /// Logs what the Agon sends while no transfer or command is running.
    fn monitor(&self) {
        let (link, log, stop, busy) = (self.link.clone(), self.log.clone(), self.stop.clone(), self.busy.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while !stop.load(Ordering::Relaxed) {
                let r = match link.lock() {
                    Ok(mut l) => l.read(&mut buf),
                    Err(_) => break,
                };
                match r {
                    Ok(n) => {
                        log.push(&buf[..n]);
                        if busy.saw(&buf[..n]) {
                            log.state(false);
                        }
                    }
                    Err(e) => {
                        log.push_text(&format!("\n[FileStar] {e}\n"));
                        break;
                    }
                }
                // a transfer waiting for the port gets it now
                std::thread::sleep(Duration::from_millis(5));
            }
        });
    }

    pub fn log_text(&self) -> String {
        self.log.text()
    }

    fn fail(&self, e: Fail) -> String {
        let m = e.message(&self.cfg().port, &self.cfg().receiver, self.cfg().console);
        if e != Fail::Cancelled {
            self.log.push_text(&format!("\n[FileStar] {m}\n"));
        }
        m
    }

    /// Runs `f` with the line to itself (the background reader waits), after
    /// the VDP's boot time. `p` can stop it.
    async fn with_line<T: Send + 'static>(&self, p: Option<Progress>, f: impl FnOnce(&mut Sender<'_>) -> Result<T, Fail> + Send + 'static) -> Result<T, String> {
        if self.busy.running.load(Ordering::SeqCst) {
            return Err(running_message());
        }
        let (link, log, t, opened) = (self.link.clone(), self.log.clone(), self.timing, *self.opened.lock().unwrap());
        let r = tokio::task::spawn_blocking(move || -> Result<T, Fail> {
            // the VDP may have been reset by the opening of the port (or by Reset)
            if let Some(left) = BOOT_TIME.checked_sub(opened.elapsed()) {
                std::thread::sleep(left);
            }
            let mut guard = link.lock().map_err(|_| Fail::Io("lock".into()))?;
            let l: &mut dyn Link = &mut **guard;
            let logf = |b: &[u8]| log.push(b);
            let cancel = || p.as_ref().is_some_and(|p| p.cancelled());
            let mut s = Sender::new(l, t, &logf, &cancel);
            f(&mut s)
        })
        .await
        .map_err(|e| e.to_string())?;
        r.map_err(|e| self.fail(e))
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        if self.cfg().console {
            let path = path.to_string();
            return self.with_line(None, move |s| s.dir(&path)).await;
        }
        let dir = path.trim_end_matches('/');
        let mut out: Vec<Entry> = vec![];
        let mut add = |rest: &str, size: u64, mtime: Option<i64>, is_dir: bool| {
            let (name, deeper) = match rest.split_once('/') {
                Some((n, _)) => (n, true),
                None => (rest, false),
            };
            let dir = is_dir || deeper;
            if name.is_empty() || out.iter().any(|e| e.name == name && e.dir == dir) {
                if let Some(e) = out.iter_mut().find(|e| e.name == name && !e.dir && !dir) {
                    e.size = size;
                    e.mtime = mtime;
                }
                return;
            }
            out.push(Entry { name: name.into(), dir, size: if dir { 0 } else { size }, mtime: if dir { None } else { mtime }, perms: None, link: false });
        };
        let under = |p: &str| p.strip_prefix(dir).and_then(|r| r.strip_prefix('/')).map(|r| r.to_string());
        for p in self.dirs.lock().unwrap().iter() {
            if let Some(r) = under(p) {
                add(&r, 0, None, true);
            }
        }
        for (p, size, mtime) in self.sent.lock().unwrap().iter() {
            if let Some(r) = under(p) {
                add(&r, *size, Some(*mtime), false);
            }
        }
        sort_entries(&mut out);
        Ok(out)
    }

    /// `mkdir`, checked in a fresh listing of the parent folder.
    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        let p = path.trim_end_matches('/').to_string();
        if !self.cfg().console {
            let mut d = self.dirs.lock().unwrap();
            if !d.contains(&p) {
                d.push(p);
            }
            return Err(tr("Konzol mód nélkül a mappát az Agonon kell létrehozni (MKDIR). A mappanézethez és a mappák létrehozásához kapcsold be a konzol módot (VDU 23 0 254 1).", "Without console mode, make the folder on the Agon (MKDIR). For the folder view and making folders, switch console mode on (VDU 23 0 254 1)."));
        }
        self.with_line(None, move |s| {
            check_arg(&p)?;
            let r = s.command(&format!("mkdir {p}"))?;
            let there = s.dir(&parent(&p))?;
            if there.iter().any(|e| e.dir && e.name.eq_ignore_ascii_case(base_name(&p))) {
                Ok(())
            } else {
                Err(Fail::Mos(if r.lines.is_empty() { tr(&format!("a mappa nem jött létre: {p}"), &format!("the folder was not made: {p}")) } else { r.text() }))
            }
        })
        .await
    }

    /// `delete`; a folder is emptied first (deepest items first).
    pub async fn remove(&self, path: &str, dir: bool) -> Result<(), String> {
        if !self.cfg().console {
            return Err(send_only());
        }
        let p = path.trim_end_matches('/').to_string();
        self.with_line(None, move |s| {
            fn del(s: &mut Sender<'_>, path: &str, dir: bool) -> Result<Reply, Fail> {
                check_arg(path)?;
                if dir {
                    for e in s.dir(path)? {
                        del(s, &format!("{path}/{}", e.name), e.dir)?;
                    }
                    // dir() went into the folder, and MOS cannot delete the folder it is in
                    // ("Access denied or directory full")
                    s.cd(&parent(path))?;
                }
                s.command(&format!("delete {path}"))
            }
            let r = del(s, &p, dir)?;
            if s.dir(&parent(&p))?.iter().any(|e| e.name.eq_ignore_ascii_case(base_name(&p))) {
                return Err(Fail::Mos(if r.lines.is_empty() { tr(&format!("nem törlődött: {p}"), &format!("not deleted: {p}")) } else { r.text() }));
            }
            Ok(())
        })
        .await
    }

    /// `rename old new`, checked in a fresh listing.
    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        if !self.cfg().console {
            return Err(send_only());
        }
        let (from, to) = (from.trim_end_matches('/').to_string(), to.trim_end_matches('/').to_string());
        self.with_line(None, move |s| {
            check_arg(&from)?;
            check_arg(&to)?;
            let r = s.command(&format!("rename {from} {to}"))?;
            let there = s.dir(&parent(&to))?;
            let has = |n: &str| there.iter().any(|e| e.name.eq_ignore_ascii_case(n));
            if has(base_name(&to)) && (parent(&from) != parent(&to) || from.eq_ignore_ascii_case(&to) || !has(base_name(&from))) {
                Ok(())
            } else {
                Err(Fail::Mos(if r.lines.is_empty() { tr(&format!("nem nevezhető át: {from}"), &format!("cannot rename {from}")) } else { r.text() }))
            }
        })
        .await
    }

    /// A file copied on the Agon itself (MOS `copy`), checked in the target folder.
    pub async fn copy(&self, from: &str, to: &str) -> Result<(), String> {
        if !self.cfg().console {
            return Err(send_only());
        }
        let (from, to) = (from.trim_end_matches('/').to_string(), to.trim_end_matches('/').to_string());
        self.with_line(None, move |s| {
            check_arg(&from)?;
            check_arg(&to)?;
            if s.dir(&parent(&to))?.iter().any(|e| e.name.eq_ignore_ascii_case(base_name(&to))) {
                return Err(Fail::Mos(tr(&format!("már létezik: {to}"), &format!("already exists: {to}"))));
            }
            let r = s.command(&format!("copy {from} {to}"))?;
            if s.dir(&parent(&to))?.iter().any(|e| e.name.eq_ignore_ascii_case(base_name(&to))) {
                Ok(())
            } else {
                Err(Fail::Mos(if r.lines.is_empty() { tr(&format!("nem másolható: {from}"), &format!("cannot copy {from}")) } else { r.text() }))
            }
        })
        .await
    }

    /// A file of the Agon, received here (console mode only): with `sendhex`,
    /// or with `ymodem -s` when the site says envenomator's ymodem is there.
    pub async fn download(&self, remote: &str, local: &str, p: Progress) -> Result<(), String> {
        if !self.cfg().console {
            return Err(no_download());
        }
        let remote = remote.to_string();
        let pp = p.clone();
        if !self.cfg().ymodem_send {
            let get = |remote: String, pp: Progress| {
                self.with_line(Some(p.clone()), move |s| {
                    let mut size = |n: u64| pp.set_total(n);
                    let mut got = |n: u64| {
                        let _ = pp.add(n);
                    };
                    match s.sendhex(&remote, &mut size, &mut got) {
                        Err(Fail::NoSendhex) => Ok(None),
                        r => r.map(Some),
                    }
                })
            };
            let (data, current) = match get(remote.clone(), pp.clone()).await? {
                Some(r) => r,
                None => {
                    // not installed: FileStar puts its own in /bin (with the
                    // receiver) and tries again
                    self.update_sendhex(false).await.map_err(|e| format!("{}\n{e}", self.fail(Fail::NoSendhex)))?;
                    get(remote, pp).await?.ok_or_else(|| self.fail(Fail::NoSendhex))?
                }
            };
            tokio::fs::write(local, data).await.map_err(|e| format!("{local}: {e}"))?;
            if !current && !self.sendhex_updated.swap(true, Ordering::Relaxed) {
                if let Err(e) = self.update_sendhex(true).await {
                    self.log.push_text(&format!("[FileStar] sendhex: {e}\n"));
                }
            }
            return Ok(());
        }
        let files = self
            .with_line(Some(p.clone()), move |s| {
                check_arg(&remote)?;
                s.cd(&parent(&remote))?;
                s.link.write(&keys(&format!("ymodem -s {}", base_name(&remote))))?;
                // the echo, then silence while ymodem starts and hands the file to
                // the VDP; MOS without it says "Invalid command" and prints its
                // prompt: then no 'C' may be sent (it would be typed at the prompt)
                let said = s.settle_text(s.t.launch, Duration::from_secs(120))?;
                if screen_lines(&said).last().is_some_and(|l| prompt_cwd(l).is_some()) {
                    return Err(Fail::NoSender);
                }
                let mut size = |n: u64| pp.set_total(n);
                let mut got = |n: u64| {
                    let _ = pp.add(n);
                };
                let files = s.receive_batch(&mut size, &mut got)?;
                // ymodem ends and MOS prints its prompt
                s.settle(Duration::from_millis(500), Duration::from_secs(5))?;
                Ok(files)
            })
            .await?;
        let Some((_, data)) = files.into_iter().next() else {
            return Err(self.fail(Fail::NoSender));
        };
        tokio::fs::write(local, data).await.map_err(|e| format!("{local}: {e}"))
    }

    /// Puts FileStar's own sendhex in /bin over the cable (with the receiver):
    /// the Agon's older one draws every hex line on its screen. Once a session;
    /// a failure only goes to the log.
    async fn update_sendhex(&self, old: bool) -> Result<(), String> {
        let p = Progress::new(None, String::new(), 0, Arc::new(AtomicBool::new(false)));
        let Some((_, bin)) = KIT.iter().find(|(n, _)| *n == "sendhex.bin") else { return Ok(()) };
        self.log.push_text(&if old {
            tr("\n[FileStar] az Agon sendhex programja régi (kiírja a képernyőre a fájlt): a FileStar a sajátját teszi a /bin mappába\n", "\n[FileStar] the Agon's sendhex is an old one (it prints the file on the screen): FileStar puts its own in /bin\n")
        } else {
            tr("\n[FileStar] nincs sendhex az Agonon: a FileStar a sajátját teszi a /bin mappába\n", "\n[FileStar] the Agon has no sendhex: FileStar puts its own in /bin\n")
        });
        self.sendhex_updated.store(true, Ordering::Relaxed);
        self.mkdir("/bin").await?;
        self.send(vec![Outgoing { remote: "/bin/sendhex.bin".into(), data: bin.to_vec() }], p).await
    }

    /// Puts FileStar's Agon programs (recv.bin, sendhex.bin) in /bin over the
    /// cable, with the receiver (console mode).
    pub async fn install_kit(&self) -> Result<(), String> {
        if !self.cfg().console {
            return Err(tr("Ehhez kapcsold be a konzol módot az oldal beállításaiban.", "Switch console mode on in the site's settings for this."));
        }
        let p = Progress::new(None, String::new(), 0, Arc::new(AtomicBool::new(false)));
        let files = KIT.iter().map(|(n, b)| Outgoing { remote: format!("/bin/{n}"), data: b.to_vec() }).collect();
        self.mkdir("/bin").await?;
        self.send(files, p).await?;
        self.sendhex_updated.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub async fn upload(&self, local: &str, remote: &str, p: Progress) -> Result<(), String> {
        let data = tokio::fs::read(local).await.map_err(|e| format!("{local}: {e}"))?;
        self.send(vec![Outgoing { remote: remote.into(), data }], p).await
    }

    /// Sends the files as one YMODEM batch. In console mode the receiver is
    /// started in the folder that holds them all; else it runs in the target folder.
    pub async fn send(&self, files: Vec<Outgoing>, p: Progress) -> Result<(), String> {
        let base = if self.cfg().console { common_dir(&files.iter().map(|f| f.remote.as_str()).collect::<Vec<_>>()) } else { self.cfg().home.clone() };
        let mut batch = vec![];
        for f in files {
            let name = agon_name(&base, &f.remote);
            if f.data.is_empty() {
                return Err(tr(&format!("Üres fájl nem küldhető az Agonra: {name}"), &format!("An empty file cannot be sent to the Agon: {name}")));
            }
            if name.len() > MAX_NAME || name.contains('\0') {
                return Err(tr(&format!("Túl hosszú név (legfeljebb {MAX_NAME} karakter): {name}"), &format!("Name too long (at most {MAX_NAME} characters): {name}")));
            }
            batch.push((f.remote, name, f.data));
        }
        let total: u64 = batch.iter().map(|(_, _, d)| d.len() as u64).sum();
        let record: Vec<(String, u64)> = batch.iter().map(|(r, _, d)| (r.clone(), d.len() as u64)).collect();
        let files: Vec<(String, Vec<u8>)> = batch.into_iter().map(|(_, n, d)| (n, d)).collect();
        p.set_total(total);
        p.emit(true);
        let (console, receiver, log) = (self.cfg().console, self.cfg().receiver.clone(), self.log.clone());
        let pp = p.clone();
        self.with_line(Some(p.clone()), move |s| {
            if console {
                s.cd(&base)?;
                log.push_text(&format!("\n[FileStar] {receiver}\n"));
                s.type_line(&receiver, false)?;
            } else {
                s.link.clear_input();
                log.push_text(&tr(&format!("\n[FileStar] várakozás a fogadóra ({receiver})…\n"), &format!("\n[FileStar] waiting for the receiver ({receiver})…\n")));
            }
            let mut add = |n: u64| {
                let _ = pp.add(n);
            };
            s.send_batch(&files, &mut add)?;
            log.push_text(&tr("\n[FileStar] elküldve; az Agon most írja a fájlokat az SD kártyára\n", "\n[FileStar] sent; the Agon now writes the files to the SD card\n"));
            // the VDP has the files in its memory and hands them to the eZ80 now:
            // nothing may be typed meanwhile (it would be a byte of a file). In
            // console mode the receiver ends and MOS prints its prompt: done.
            let most = Duration::from_secs(3) + Duration::from_millis(total / 20);
            if console {
                s.wait_prompt(most * 3)?;
            } else {
                s.drain(most)?;
            }
            Ok(())
        })
        .await?;
        if !console {
            let mut sent = self.sent.lock().unwrap();
            for (remote, size) in record {
                sent.retain(|(p, _, _)| *p != remote);
                sent.push((remote, size, now_secs()));
            }
        }
        Ok(())
    }

    /// A command line typed on the Agon (console mode), from the Console window.
    pub fn type_line(&self, line: &str) -> Result<(), String> {
        if !self.cfg().console {
            return Err(tr("Ehhez kapcsold be a konzol módot az oldal beállításaiban.", "Switch console mode on in the site's settings for this."));
        }
        // MOS (or a program) is busy with it until the prompt is back
        self.write_now(&keys(line), true)
    }

    /// Writes to the Agon now. The reader of the console text lets go of the
    /// port every few ms; a transfer holds it.
    fn write_now(&self, data: &[u8], starts: bool) -> Result<(), String> {
        debug_assert!(!data.contains(&CTRL_Z));
        let end = Instant::now() + Duration::from_millis(300);
        loop {
            if let Ok(mut l) = self.link.try_lock() {
                if starts && !self.busy.running.load(Ordering::SeqCst) {
                    self.busy.start();
                    self.log.state(true);
                }
                return l.write(data).map_err(|e| e.to_string());
            }
            if Instant::now() >= end {
                return Err(tr("Épp átvitel vagy parancs fut az Agonon.", "A transfer or command is running on the Agon."));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A key that is not a character: Escape (stops most MOS commands, BASIC
    /// and many programs) or Ctrl-C. Never Ctrl-Z: it opens the ZDI debugger.
    pub fn key(&self, key: &str) -> Result<(), String> {
        if !self.cfg().console {
            return Err(tr("Ehhez kapcsold be a konzol módot az oldal beállításaiban.", "Switch console mode on in the site's settings for this."));
        }
        let b = match key {
            "escape" => 0x1B,
            "ctrl-c" => 0x03,
            k => return Err(format!("unknown key: {k}")),
        };
        self.write_now(&[b], false)
    }

    /// Whether a program (or a typed command) runs on the Agon.
    pub fn running(&self) -> bool {
        self.busy.running.load(Ordering::SeqCst)
    }

    /// Starts a program of the SD card (console mode): in its folder, with
    /// `args`. Its output comes in the console text; FileStar types nothing
    /// else until MOS prints its prompt again.
    pub async fn run(&self, path: &str, args: &str) -> Result<(), String> {
        if !self.cfg().console {
            return Err(tr("Program indításához konzol mód kell (az Agonon és az oldal beállításaiban).", "Starting a program needs console mode (on the Agon and in the site's settings)."));
        }
        let path = path.trim_end_matches('/').to_string();
        let args: String = args.chars().filter(|c| (' '..='~').contains(c)).collect();
        let (busy, log) = (self.busy.clone(), self.log.clone());
        self.with_line(None, move |s| {
            check_arg(&path)?;
            s.cd(&parent(&path))?;
            let mut lines = run_lines(&path, args.trim());
            let line = lines.pop().unwrap_or_default();
            for pre in lines {
                // "load …": quiet when it worked
                let r = s.command(&pre)?;
                if !r.lines.is_empty() {
                    return Err(Fail::Mos(r.text()));
                }
            }
            log.push_text(&format!("\n[FileStar] {line}\n"));
            busy.start();
            log.state(true);
            s.link.write(&keys(&line))?;
            Ok(())
        })
        .await
    }

    /// Resets the whole Agon (eZ80 and VDP) through the USB cable's modem
    /// lines, waits for it to boot and, in console mode, for the MOS prompt
    /// (console mode comes back only if autoexec.txt switches it on).
    /// Gives the folder MOS is in.
    pub async fn reset(&self) -> Result<String, String> {
        let link = self.link.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let end = Instant::now() + Duration::from_secs(3);
            let mut l = loop {
                if let Ok(l) = link.try_lock() {
                    break l;
                }
                if Instant::now() >= end {
                    return Err(tr("Épp átvitel fut az Agonon: várd meg, vagy szakítsd meg.", "A transfer is running on the Agon: wait for it or cancel it."));
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            for &(dtr, rts, ms) in RESET {
                l.lines(dtr, rts).map_err(|e| tr(&format!("Az Agon nem indítható újra innen: {e}"), &format!("The Agon cannot be reset from here: {e}")))?;
                std::thread::sleep(Duration::from_millis(ms));
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())??;
        self.busy.running.store(false, Ordering::SeqCst);
        self.log.state(false);
        *self.opened.lock().unwrap() = Instant::now();
        self.log.push_text(&tr("\n[FileStar] az Agon újraindul…\n", "\n[FileStar] the Agon restarts…\n"));
        if !self.cfg().console {
            return Ok(self.cfg().home.clone());
        }
        let r = self
            .with_line(None, |s| {
                s.settle(Duration::from_millis(500), Duration::from_secs(10))?;
                match s.command("") {
                    Err(Fail::NoPrompt(_)) => Err(Fail::Mos(no_console_after_reset())),
                    r => r,
                }
            })
            .await?;
        Ok(r.cwd)
    }

    pub async fn close(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Agon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

// ───────────────────────────── SD card kit ─────────────────────────────

/// The Agon programs FileStar needs (from LZ80N-Agon's tools): put in /bin.
pub const KIT: &[(&str, &[u8])] = &[("recv.bin", include_bytes!("../agon/recv.bin")), ("sendhex.bin", include_bytes!("../agon/sendhex.bin"))];
/// The line of autoexec.txt that switches console mode on at every start
pub const CONSOLE_LINE: &str = "VDU 23 0 254 1";

/// autoexec.txt with the console line added (once): `None` if it is there.
pub fn autoexec_with_console(old: Option<&str>) -> Option<String> {
    let Some(old) = old else { return Some(format!("{CONSOLE_LINE}\n")) };
    let norm = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
    if old.lines().any(|l| {
        let l = norm(l);
        l == CONSOLE_LINE || l == "VDU 23,0,254,1" || l == "SET CONSOLE 1"
    }) {
        return None;
    }
    let nl = if old.contains("\r\n") { "\r\n" } else { "\n" };
    let sep = if old.is_empty() || old.ends_with('\n') { "" } else { nl };
    Some(format!("{old}{sep}{CONSOLE_LINE}{nl}"))
}

/// Writes the kit into `root` (the SD card, or any folder): bin/recv.bin,
/// bin/sendhex.bin and, if `autoexec`, the console line in autoexec.txt.
/// Returns the paths written, relative to `root`.
pub fn save_kit(root: &std::path::Path, autoexec: bool) -> Result<Vec<String>, String> {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    let mut done = vec![];
    for (name, bytes) in KIT {
        let p = bin.join(name);
        std::fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
        done.push(format!("bin/{name}"));
    }
    if autoexec {
        // an existing file keeps its name's case (FAT does not care, the user might)
        let found = std::fs::read_dir(root).ok().and_then(|d| d.flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("autoexec.txt"))));
        let p = found.clone().unwrap_or_else(|| root.join("autoexec.txt"));
        let old = match &found {
            Some(f) => Some(std::fs::read(f).map_err(|e| format!("{}: {e}", f.display()))?),
            None => None,
        };
        let old = old.map(|b| String::from_utf8_lossy(&b).into_owned());
        if let Some(new) = autoexec_with_console(old.as_deref()) {
            std::fs::write(&p, new).map_err(|e| format!("{}: {e}", p.display()))?;
            done.push(p.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    Ok(done)
}

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn autoexec_console_line() {
        assert_eq!(autoexec_with_console(None).as_deref(), Some("VDU 23 0 254 1\n"));
        assert_eq!(autoexec_with_console(Some("SET KEYBOARD 1")).as_deref(), Some("SET KEYBOARD 1\nVDU 23 0 254 1\n"));
        assert_eq!(autoexec_with_console(Some("cd /x\r\n")).as_deref(), Some("cd /x\r\nVDU 23 0 254 1\r\n"));
        assert_eq!(autoexec_with_console(Some("vdu 23  0 254 1\n")), None);
        assert_eq!(autoexec_with_console(Some("SET Console 1\n")), None);
    }

    #[test]
    fn kit_written_once() {
        let d = std::env::temp_dir().join(format!("filestar-kit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("AUTOEXEC.TXT"), "SET KEYBOARD 1\n").unwrap();
        let w = save_kit(&d, true).unwrap();
        assert_eq!(w, vec!["bin/recv.bin", "bin/sendhex.bin", "AUTOEXEC.TXT"]);
        assert_eq!(std::fs::read_to_string(d.join("AUTOEXEC.TXT")).unwrap(), "SET KEYBOARD 1\nVDU 23 0 254 1\n");
        assert_eq!(save_kit(&d, true).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender as Tx};

    /// One end of an in-memory serial line.
    pub struct Pipe {
        rx: Receiver<Vec<u8>>,
        tx: Tx<Vec<u8>>,
        buf: VecDeque<u8>,
    }

    pub fn pipe() -> (Pipe, Pipe) {
        let (a_tx, b_rx) = channel();
        let (b_tx, a_rx) = channel();
        (Pipe { rx: a_rx, tx: a_tx, buf: VecDeque::new() }, Pipe { rx: b_rx, tx: b_tx, buf: VecDeque::new() })
    }

    impl Link for Pipe {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.buf.is_empty() {
                match self.rx.recv_timeout(Duration::from_millis(5)) {
                    Ok(v) => self.buf.extend(v),
                    Err(RecvTimeoutError::Timeout) => return Ok(0),
                    Err(RecvTimeoutError::Disconnected) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed")),
                }
            }
            while let Ok(v) = self.rx.try_recv() {
                self.buf.extend(v);
            }
            let n = out.len().min(self.buf.len());
            for (i, b) in self.buf.drain(..n).enumerate() {
                out[i] = b;
            }
            Ok(n)
        }
        fn write(&mut self, data: &[u8]) -> io::Result<()> {
            self.tx.send(data.to_vec()).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }
    }

    impl Pipe {
        /// The next byte within `d`; Err when the other end is gone.
        fn next(&mut self, d: Duration) -> Result<Option<u8>, ()> {
            let end = Instant::now() + d;
            let mut b = [0u8; 1];
            while Instant::now() < end {
                if self.read(&mut b).map_err(|_| ())? == 1 {
                    return Ok(Some(b[0]));
                }
            }
            Ok(None)
        }

        /// The next byte within `d` (the fake receiver's side).
        fn get(&mut self, d: Duration) -> Option<u8> {
            let end = Instant::now() + d;
            let mut b = [0u8; 1];
            while Instant::now() < end {
                if self.read(&mut b).ok()? == 1 {
                    return Some(b[0]);
                }
            }
            None
        }
    }

    fn quick() -> Timing {
        Timing {
            silence: Duration::from_millis(100),
            alone: Duration::from_millis(60),
            first: Duration::from_secs(3),
            reply: Duration::from_millis(500),
            next: Duration::from_millis(800),
            retries: 4,
            prompt_quiet: Duration::from_millis(30),
            command: Duration::from_millis(800),
            poll: Duration::from_millis(300),
            launch: Duration::from_millis(100),
        }
    }

    const BOOT: &[u8] = b"[   679][E][esp32-hal-misc.c:143] disableCore1WDT(): Failed to remove Core 1 IDLE task from WDT\r\n";

    #[derive(Clone, Copy, Default)]
    struct Behaviour {
        /// NAK the first data block once
        nak_once: bool,
        /// NAK every data block
        nak_always: bool,
        /// print the boot messages first
        boot: bool,
        /// cancel (CAN CAN) at the first data block
        cancel: bool,
    }

    /// A receiver like the VDP's (video/ymodem.h): 'C' every 300 ms until a
    /// block comes, ACK + 'C' after block 0, ACK after each data block and EOT.
    /// Returns the files it got, and whether the batch ended properly.
    fn fake_receiver(l: &mut Pipe, b: Behaviour) -> (Vec<(String, Vec<u8>)>, bool) {
        if b.boot {
            l.write(BOOT).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            l.write(b"ESP-ROM:esp32 Chip rev C\r\n").unwrap();
        }
        let mut files: Vec<(String, Vec<u8>)> = vec![];
        let mut size = 0usize;
        let mut expect: u8 = 0;
        let mut receiving = false;
        let mut nakked = false;
        let mut cans = 0;
        let mut idle = 0;
        let _ = l.write(&[CRC]);
        loop {
            let Some(kind) = l.get(Duration::from_millis(300)) else {
                idle += 1;
                if idle > 30 {
                    return (files, false);
                }
                if !receiving && expect == 0 {
                    let _ = l.write(&[CRC]);
                }
                continue;
            };
            idle = 0;
            match kind {
                EOT => {
                    l.write(&[ACK, CRC]).unwrap();
                    receiving = false;
                    expect = 0;
                }
                CAN => {
                    cans += 1;
                    if cans > 1 {
                        return (files, false);
                    }
                }
                SOH | STX => {
                    cans = 0;
                    let n = if kind == SOH { 128 } else { 1024 };
                    let mut blk = vec![];
                    while blk.len() < n + 4 {
                        match l.get(Duration::from_millis(300)) {
                            Some(x) => blk.push(x),
                            None => break,
                        }
                    }
                    if blk.len() < n + 4 {
                        continue;
                    }
                    let ok = crc16(&blk[2..]) == 0 && blk[0] == expect && blk[1] == 255 - expect;
                    let data = &blk[2..2 + n];
                    if !receiving && blk[0] == 0 && data[0] == 0 {
                        l.write(&[ACK]).unwrap();
                        return (files, true);
                    }
                    if !ok {
                        l.write(&[NAK]).unwrap();
                        continue;
                    }
                    if !receiving {
                        let z = data.iter().position(|&c| c == 0).unwrap();
                        let name = String::from_utf8(data[..z].to_vec()).unwrap();
                        let sz: String = data[z + 1..].iter().take_while(|&&c| c != b' ').map(|&c| c as char).collect();
                        size = sz.parse().unwrap();
                        files.push((name, vec![]));
                        receiving = true;
                        l.write(&[ACK]).unwrap();
                        l.write(b"1 - noise in between\r\n").unwrap(); // the VDP's own text may come too
                        l.write(&[CRC]).unwrap();
                    } else {
                        if b.cancel {
                            l.write(&[CAN, CAN]).unwrap();
                            return (files, false);
                        }
                        if b.nak_always || (b.nak_once && !nakked) {
                            nakked = true;
                            l.write(&[NAK]).unwrap();
                            continue;
                        }
                        let f = &mut files.last_mut().unwrap().1;
                        let take = n.min(size - f.len());
                        f.extend_from_slice(&data[..take]);
                        l.write(&[ACK]).unwrap();
                    }
                    expect = expect.wrapping_add(1);
                }
                _ => {}
            }
        }
    }

    /// The sender's result, the files the receiver got, whether the batch was
    /// closed, the logged text and the bytes counted as sent.
    type Outcome = (Result<(), Fail>, Vec<(String, Vec<u8>)>, bool, String, u64);

    fn run(files: Vec<(String, Vec<u8>)>, b: Behaviour, cancel_after: Option<u64>) -> Outcome {
        let (mut ours, theirs) = pipe();
        let rx = std::thread::spawn(move || fake_receiver(&mut { theirs }, b));
        let logged = Mutex::new(Vec::<u8>::new());
        let log = |x: &[u8]| logged.lock().unwrap().extend_from_slice(x);
        let count = std::sync::atomic::AtomicU64::new(0);
        let cancel = || cancel_after.is_some_and(|n| count.load(Ordering::Relaxed) >= n);
        let r = {
            let mut s = Sender::new(&mut ours, quick(), &log, &cancel);
            let mut add = |n: u64| {
                count.fetch_add(n, Ordering::Relaxed);
            };
            s.send_batch(&files, &mut add)
        };
        drop(ours);
        let (got, ended) = rx.join().unwrap();
        let text = String::from_utf8_lossy(&logged.lock().unwrap()).into_owned();
        (r, got, ended, text, count.load(Ordering::Relaxed))
    }

    #[test]
    fn crc16_xmodem() {
        assert_eq!(crc16(b"123456789"), 0x31C3);
        assert_eq!(crc16(&[]), 0);
        // the CRC appended makes the receiver's check come out 0
        let b = block(1, b"hello", 1024, CTRL_Z);
        assert_eq!(crc16(&b[3..]), 0);
    }

    #[test]
    fn framing() {
        let b = block(0, &header("examples/fps.bin", 4321), 128, 0);
        assert_eq!(b.len(), 133);
        assert_eq!(&b[..3], &[SOH, 0, 255]);
        assert_eq!(&b[3..3 + 22], b"examples/fps.bin\x004321 ");
        assert!(b[3 + 22..131].iter().all(|&c| c == 0));
        let c = crc16(&b[3..131]);
        assert_eq!(&b[131..], &[(c >> 8) as u8, c as u8]);

        let d = block(7, &[0xAA; 1000], 1024, CTRL_Z);
        assert_eq!(d.len(), 1029);
        assert_eq!(&d[..3], &[STX, 7, 248]);
        assert!(d[3 + 1000..1027].iter().all(|&c| c == CTRL_Z));
        assert_eq!(block(255, &[1], 1024, CTRL_Z)[2], 0);

        // the end of the batch: an empty block 0
        let e = block(0, &[], 128, 0);
        assert!(e[3..131].iter().all(|&c| c == 0));
    }

    #[test]
    fn typed_keys_are_safe() {
        assert_eq!(keys("cd /bin"), b"cd /bin\r");
        assert_eq!(keys("a\x1Ab\u{e9}\n"), b"ab\r");
    }

    #[test]
    fn names_under_the_target() {
        assert_eq!(agon_name("/", "/fps.bin"), "fps.bin");
        assert_eq!(agon_name("/", "/examples/fps.bin"), "examples/fps.bin");
        assert_eq!(agon_name("/games", "/games/x.bin"), "x.bin");
        assert_eq!(agon_name("/games", "/gamesx/x.bin"), "/gamesx/x.bin");
        assert_eq!(agon_name("/games", "/bin/x.bin"), "/bin/x.bin");
    }

    /// Bytes written by a thread at given times.
    fn script(steps: Vec<(u64, &'static [u8])>) -> Pipe {
        let (ours, mut theirs) = pipe();
        std::thread::spawn(move || {
            let start = Instant::now();
            for (ms, bytes) in steps {
                let at = start + Duration::from_millis(ms);
                if let Some(d) = at.checked_duration_since(Instant::now()) {
                    std::thread::sleep(d);
                }
                if theirs.write(bytes).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
        ours
    }

    fn start(steps: Vec<(u64, &'static [u8])>, within: u64) -> (Result<(), Fail>, Duration) {
        let mut l = script(steps);
        let log = |_: &[u8]| {};
        let cancel = || false;
        let t0 = Instant::now();
        let r = Sender::new(&mut l, quick(), &log, &cancel).wait_start(Duration::from_millis(within));
        (r, t0.elapsed())
    }

    #[test]
    fn start_c_is_not_a_letter_of_the_boot_text() {
        // only the boot text: its 'C's are not requests
        let (r, _) = start(vec![(0, BOOT), (30, b"Core 1"), (60, b"C"), (61, b"PU")], 600);
        assert_eq!(r, Err(Fail::NoReceiver));
        // a 'C' right after text (no silence before it) is not taken either
        let (r, _) = start(vec![(0, BOOT), (20, b"C")], 500);
        assert_eq!(r, Err(Fail::NoReceiver));
        // the boot text, silence, then the receiver's lone 'C'
        let (r, took) = start(vec![(0, BOOT), (300, b"C")], 2000);
        assert_eq!(r, Ok(()));
        assert!(took >= Duration::from_millis(300), "{took:?}");
        // a 'C' after silence but followed by more text is a message too; the next lone one counts
        let (r, took) = start(vec![(200, b"C"), (220, b"ommand?"), (500, b"C")], 2000);
        assert_eq!(r, Ok(()));
        assert!(took >= Duration::from_millis(500), "{took:?}");
    }

    #[test]
    fn batch_to_a_fake_receiver() {
        let big: Vec<u8> = (0..5000u32).map(|i| (i * 7 + 3) as u8).collect();
        let exact = vec![0x1A; 2048]; // Ctrl-Z content, a whole number of blocks
        let files = vec![("fps.bin".to_string(), big.clone()), ("examples/one.txt".to_string(), b"x".to_vec()), ("z.bin".to_string(), exact.clone())];
        let (r, got, ended, log, count) = run(files.clone(), Behaviour { boot: true, nak_once: true, ..Default::default() }, None);
        assert_eq!(r, Ok(()));
        assert!(ended, "the batch was not closed");
        assert_eq!(got, files);
        assert_eq!(count, 5000 + 1 + 2048);
        assert!(log.contains("disableCore1WDT"), "{log}");
    }

    #[test]
    fn many_blocks_wrap_the_block_number() {
        let big: Vec<u8> = (0..300 * 1024 + 5).map(|i| (i % 251) as u8).collect();
        let files = vec![("big.bin".to_string(), big)];
        let (r, got, ended, _, _) = run(files.clone(), Behaviour::default(), None);
        assert_eq!(r, Ok(()));
        assert!(ended);
        assert_eq!(got, files);
    }

    #[test]
    fn retries_run_out() {
        let (r, _, ended, _, _) = run(vec![("a.bin".into(), vec![1; 10])], Behaviour { nak_always: true, ..Default::default() }, None);
        assert_eq!(r, Err(Fail::Retries("a.bin".into())));
        assert!(!ended);
    }

    #[test]
    fn receiver_cancels() {
        let (r, _, _, _, _) = run(vec![("a.bin".into(), vec![1; 10])], Behaviour { cancel: true, ..Default::default() }, None);
        assert_eq!(r, Err(Fail::ReceiverCancelled("a.bin".into())));
    }

    #[test]
    fn user_cancels() {
        let (r, got, ended, _, count) = run(vec![("a.bin".into(), vec![1; 4096])], Behaviour::default(), Some(2048));
        assert_eq!(r, Err(Fail::Cancelled));
        assert_eq!(count, 2048);
        assert!(!ended);
        assert_eq!(got[0].1.len(), 2048);
    }

    #[test]
    fn no_receiver() {
        let (mut ours, _theirs) = pipe();
        let log = |_: &[u8]| {};
        let cancel = || false;
        let mut t = quick();
        t.first = Duration::from_millis(300);
        let r = Sender::new(&mut ours, t, &log, &cancel).send_batch(&[("a".into(), vec![1])], &mut |_| {});
        assert_eq!(r, Err(Fail::NoReceiver));
    }

    #[test]
    fn printable_log() {
        let l = Log::new(None, "s1".into());
        l.push(b"\x16\x00A:/ *dir\r\nfps.bin\r\x1b");
        assert_eq!(l.text(), "A:/ *dir\nfps.bin\n");
    }

    /// Raw bytes of `dir -l` captured from an Agon (MOS 3.0.2, VDP 2.16, console mode).
    const DIR_SAMPLE: &[u8] = b"dir -l\r\nVolume: BOOT-AGON\r\nDirectory: /lz80n/examples\r\n\r\n\x112026/12/14\t20:21 D          0 \x11assets\n\r\x112026/12/14\t20:21 D          0 \x11lib\n\r\x112026/12/14\t20:21         2055 \x11banks.lz80n\n\r\x112026/12/14\t20:46        12345 \x11fps bin.bin\n\r/lz80n/examples *";

    #[test]
    fn dir_listing_of_mos() {
        let lines = screen_lines(DIR_SAMPLE);
        assert_eq!(prompt_cwd(lines.last().unwrap()).as_deref(), Some("/lz80n/examples"));
        let v: Vec<Entry> = lines.iter().filter_map(|l| parse_dir_line(l)).collect();
        let got: Vec<(&str, bool, u64)> = v.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect();
        assert_eq!(got, vec![("assets", true, 0), ("lib", true, 0), ("banks.lz80n", false, 2055), ("fps bin.bin", false, 12345)]);
        use chrono::TimeZone;
        let t = chrono::Local.with_ymd_and_hms(2026, 12, 14, 20, 21, 0).unwrap().timestamp();
        assert_eq!(v[2].mtime, Some(t));
        assert!(parse_dir_line("Volume: BOOT-AGON").is_none());
        assert!(parse_dir_line("Directory: /x").is_none());
        assert!(parse_dir_line("2 files, 4096 bytes").is_none());
        // files without a time stamp (day 00) are listed, without a time
        let e = parse_dir_line("1980/01/00\t00:00        96516 xbench.bin").unwrap();
        assert_eq!((e.name.as_str(), e.dir, e.size, e.mtime), ("xbench.bin", false, 96516, None));
    }

    #[test]
    fn a_newer_session_takes_the_port() {
        let (a, _b) = pipe();
        let line: Line = Arc::new(Mutex::new(Box::new(a)));
        register("/dev/test-agon", &line);
        take_over("/dev/test-agon").unwrap();
        let e = line.lock().unwrap().write(b"x").unwrap_err();
        assert!(e.to_string().contains("FileStar"), "{e}");
        take_over("/dev/test-agon-other").unwrap();
    }

    #[test]
    fn prompts_and_names() {
        assert_eq!(prompt_cwd("/ *").as_deref(), Some("/"));
        assert_eq!(prompt_cwd("A:/bin *").as_deref(), Some("/bin"));
        assert_eq!(prompt_cwd("dir -l"), None);
        assert_eq!(prompt_cwd("Press * to continue"), None);
        assert!(same_path("/LZ80N/Examples/", "/lz80n/examples"));
        assert!(check_arg("/a/b.bin").is_ok());
        for bad in ["/a b", "/*.bin", "/a?", "/é", ""] {
            assert!(check_arg(bad).is_err(), "{bad}");
        }
        assert_eq!(common_dir(&["/g/a.bin", "/g/sub/b.bin"]), "/g");
        assert_eq!(common_dir(&["/g/a.bin"]), "/g");
        assert_eq!(common_dir(&["/a.bin", "/g/b.bin"]), "/");
        assert_eq!(parent("/g/a"), "/g");
        assert_eq!(parent("/a"), "/");
    }

    #[test]
    fn port_holders() {
        let out = "p4242\ncPython\np77\ncfilestar\n";
        assert_eq!(lsof_holders(out, 77), vec!["Python (PID 4242)".to_string()]);
        assert!(lsof_holders("", 1).is_empty());
        let m = busy_message("/dev/cu.usbserial-1", " (Python (PID 4242))");
        assert!(m.contains("/dev/cu.usbserial-1") && m.contains("4242"), "{m}");
    }

    // ───────── a fake MOS in console mode ─────────

    type Fs = std::collections::BTreeMap<String, Option<Vec<u8>>>;

    fn fs_parent(p: &str) -> String {
        parent(p)
    }

    /// Like MOS at its prompt in the VDP's console mode: echoes the keys, runs
    /// cd, dir -l, mkdir, delete, rename, recv (a YMODEM receiver) and
    /// ymodem -s (a YMODEM sender like the VDP's), then prints "<folder> *".
    fn fake_mos(mut l: Pipe, mut fs: Fs, mut cwd: String, dup_header: bool) -> (Fs, Vec<String>) {
        let mut typed = vec![];
        let abs = |cwd: &str, p: &str| if p.starts_with('/') { p.trim_end_matches('/').to_string() } else { format!("{}/{p}", cwd.trim_end_matches('/')) };
        let _ = l.write(format!("{cwd} *").as_bytes());
        loop {
            let mut line = vec![];
            loop {
                match l.next(Duration::from_secs(30)) {
                    Err(()) | Ok(None) => return (fs, typed),
                    Ok(Some(b'\r')) => break,
                    Ok(Some(b)) => {
                        assert_ne!(b, CTRL_Z, "Ctrl-Z typed: the VDP would open its debugger");
                        line.push(b);
                        l.write(&[0x11, b]).unwrap(); // the echo, with a lone VDU 17
                    }
                }
            }
            l.write(b"\r\n").unwrap();
            let line = String::from_utf8(line).unwrap();
            typed.push(line.clone());
            let words: Vec<&str> = line.split(' ').collect();
            let mut out = String::new();
            match words.as_slice() {
                [""] => {}
                ["cd", p] => {
                    let p = abs(&cwd, p);
                    let p = if p.is_empty() { "/".to_string() } else { p };
                    if p == "/" || matches!(fs.get(&p), Some(None)) {
                        cwd = p;
                    } else {
                        out = "Invalid directory\r\n".into();
                    }
                }
                ["dir", "-l", ..] if words.len() <= 3 => {
                    let at = words.get(2).map(|p| abs(&cwd, p)).filter(|p| !p.is_empty()).unwrap_or_else(|| cwd.clone());
                    if at != "/" && !matches!(fs.get(&at), Some(None)) {
                        out = "No such file or directory\r\n".into();
                    } else {
                    out = format!("Volume: BOOT-AGON\r\nDirectory: {at}\r\n\r\n");
                    let prefix = if at == "/" { "/".to_string() } else { format!("{at}/") };
                    for (p, v) in fs.iter().filter(|(p, _)| fs_parent(p) == at && p.starts_with(&prefix)) {
                        let name = &p[prefix.len()..];
                        let (d, size) = match v { None => ('D', 0), Some(b) => (' ', b.len()) };
                        out += &format!("\x112026/12/14\t20:21 {d}{size:>11} \x11{name}\n\r");
                    }
                    }
                }
                ["mkdir", p] => {
                    let p = abs(&cwd, p);
                    match fs.entry(p) {
                        std::collections::btree_map::Entry::Vacant(e) => {
                            e.insert(None);
                        }
                        _ => out = "Already exists\r\n".into(),
                    }
                }
                ["delete", p] => {
                    let p = abs(&cwd, p);
                    let has_kids = fs.keys().any(|k| k.starts_with(&format!("{p}/")));
                    // MOS 3.0.2: a folder with files in it, or the folder it is in
                    if has_kids || p == cwd { out = "Access denied or directory full\r\n".into() } else if fs.remove(&p).is_none() { out = "File not found\r\n".into() }
                }
                ["copy", a, b] => {
                    let (a, b) = (abs(&cwd, a), abs(&cwd, b));
                    match fs.get(&a).cloned() {
                        Some(Some(v)) if matches!(fs.get(&fs_parent(&b)), Some(None)) || fs_parent(&b) == "/" => {
                            fs.insert(b, Some(v));
                        }
                        _ => out = "File not found\r\n".into(),
                    }
                }
                ["rename", a, b] => {
                    let (a, b) = (abs(&cwd, a), abs(&cwd, b));
                    match fs.remove(&a) { Some(v) => { fs.insert(b, v); } None => out = "File not found\r\n".into() }
                }
                ["recv"] if !fs.contains_key("/test-no-recv") => {
                    l.write(b"Receiving... Copyright (C) nobody\r\n").unwrap();
                    let (files, _) = fake_receiver(&mut l, Behaviour::default());
                    for (n, d) in files {
                        fs.insert(abs(&cwd, &n), Some(d));
                    }
                }
                ["ymodem", "-s", n] if fs.contains_key("/bin/ymodem.bin") => {
                    let p = abs(&cwd, n);
                    if let Some(Some(data)) = fs.get(&p).cloned() {
                        fake_vdp_sender(&mut l, n, &data, dup_header);
                    } else {
                        out = "File not found\r\n".into();
                    }
                }
                ["sendhex"] if fs.contains_key("/bin/sendhex.bin") => {
                    // loading: the keys typed now are lost
                    let end = Instant::now() + Duration::from_millis(60);
                    while Instant::now() < end {
                        let _ = l.next(Duration::from_millis(5));
                    }
                    l.write(&[0x17, 0x11, 0x0C]).unwrap();
                    let mut name = vec![];
                    loop {
                        match l.next(Duration::from_secs(5)) {
                            Ok(Some(b'\r')) => break,
                            Ok(Some(b)) => name.push(b),
                            _ => return (fs, typed),
                        }
                    }
                    let name = String::from_utf8(name).unwrap();
                    typed.push(format!("(sendhex) {name}"));
                    match fs.get(&abs(&cwd, &name)) {
                        Some(Some(data)) => {
                            let mut t = format!("#SENDHEX {}\r\n", data.len());
                            for row in data.chunks(32) {
                                t += &row.iter().map(|b| format!("{b:02X}")).collect::<String>();
                                t += "\r\n";
                            }
                            let crc = if name.ends_with("bad.bin") { !crc32(data) } else { crc32(data) };
                            t += &format!("#END {crc:08X}\r\n\x17");
                            l.write(t.as_bytes()).unwrap();
                        }
                        _ => out = format!("#ERR cannot read {name}\r\n\x17"),
                    }
                }
                [prog, ..] if matches!(fs.get(&abs(&cwd, &if prog.ends_with(".bin") { prog.to_string() } else { format!("{prog}.bin") })), Some(Some(_))) => {
                    // a program: runs until Escape
                    l.write(format!("{prog} running, args {:?}\r\n", &words[1..]).as_bytes()).unwrap();
                    loop {
                        match l.next(Duration::from_secs(30)) {
                            Ok(Some(0x1B)) => break,
                            Ok(Some(b)) => typed.push(format!("(to {prog}) {}", b as char)),
                            _ => return (fs, typed),
                        }
                    }
                    out = "\r\nEscape\r\n".into();
                }
                _ => out = "Invalid command\r\n".into(),
            }
            l.write(format!("{out}{cwd} *").as_bytes()).unwrap();
        }
    }

    /// Waits for one of `want` (other bytes are skipped).
    fn expect_byte(l: &mut Pipe, want: &[u8]) -> Option<u8> {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            match l.next(Duration::from_millis(50)) {
                Ok(Some(b)) if want.contains(&b) => return Some(b),
                Err(()) => return None,
                _ => {}
            }
        }
        None
    }

    fn send_until_ack(l: &mut Pipe, blk: &[u8]) {
        for _ in 0..5 {
            l.write(blk).unwrap();
            if expect_byte(l, &[ACK, NAK]) == Some(ACK) {
                return;
            }
        }
        panic!("no ACK");
    }

    /// The VDP's sender (vdu_sys_ymodem_send): 1K blocks, the rest in 128-byte
    /// blocks. `dup_header`: block 0 twice, as when the VDP took a stray byte for no ACK.
    fn fake_vdp_sender(l: &mut Pipe, name: &str, data: &[u8], dup_header: bool) {
        expect_byte(l, &[CRC]).expect("no C");
        let head = block(0, &header(name, data.len()), 128, 0);
        if dup_header {
            l.write(&head).unwrap();
        }
        send_until_ack(l, &head);
        expect_byte(l, &[CRC]).expect("no C for the data");
        let mut num: u8 = 1;
        let mut off = 0;
        while data.len() - off >= 1024 {
            send_until_ack(l, &block(num, &data[off..off + 1024], 1024, CTRL_Z));
            off += 1024;
            num = num.wrapping_add(1);
        }
        while off < data.len() {
            let n = (data.len() - off).min(128);
            send_until_ack(l, &block(num, &data[off..off + n], 128, CTRL_Z));
            off += n;
            num = num.wrapping_add(1);
        }
        send_until_ack(l, &[EOT]);
        expect_byte(l, &[CRC]).expect("no C at the end");
        send_until_ack(l, &block(0, &[], 128, 0));
    }

    /// With envenomator's ymodem installed and chosen for downloads.
    fn console_agon(mut fs: Fs, dup_header: bool) -> (Agon, std::thread::JoinHandle<(Fs, Vec<String>)>) {
        fs.insert("/bin".into(), None);
        fs.insert("/bin/ymodem.bin".into(), Some(vec![0; 10]));
        console_agon_with(fs, dup_header, true)
    }

    fn console_agon_with(fs: Fs, dup_header: bool, ymodem_send: bool) -> (Agon, std::thread::JoinHandle<(Fs, Vec<String>)>) {
        let (ours, theirs) = pipe();
        let mos = std::thread::spawn(move || fake_mos(theirs, fs, "/".into(), dup_header));
        let cfg = Config { port: "fake".into(), home: "/games".into(), receiver: "recv".into(), console: true, ymodem_send };
        let mut a = Agon::with_link(Box::new(ours), cfg, Arc::new(Log::new(None, "s".into())));
        a.timing = quick();
        *a.opened.lock().unwrap() = Instant::now() - BOOT_TIME;
        (a, mos)
    }

    fn names(v: &[Entry]) -> Vec<(String, bool, u64)> {
        v.iter().map(|e| (e.name.clone(), e.dir, e.size)).collect()
    }

    fn progress() -> Progress {
        Progress::new(None, String::new(), 0, Arc::new(AtomicBool::new(false)))
    }

    #[tokio::test]
    async fn console_mode_folder_view() {
        let mut fs = Fs::new();
        fs.insert("/games".into(), None);
        fs.insert("/games/old".into(), None);
        fs.insert("/games/old/x.bin".into(), Some(vec![1; 10]));
        fs.insert("/games/a.bin".into(), Some((0..3000u32).map(|i| i as u8).collect()));
        let (a, mos) = console_agon(fs, false);

        let l = a.list("/games").await.unwrap();
        assert_eq!(names(&l), vec![("old".into(), true, 0), ("a.bin".into(), false, 3000)]);
        assert!(a.list("/nope").await.unwrap_err().contains("Invalid directory"));

        a.mkdir("/games/new").await.unwrap();
        a.mkdir("/games/new").await.unwrap(); // it is there: fine (an upload makes its folders first)
        assert!(a.mkdir("/nope/new").await.is_err());
        // into the folder the pane shows (recv runs in the folder that holds them all)
        a.send(vec![Outgoing { remote: "/games/new/b.bin".into(), data: vec![7; 1500] }, Outgoing { remote: "/games/new/c.txt".into(), data: b"hi".to_vec() }], progress()).await.unwrap();
        assert_eq!(names(&a.list("/games/new").await.unwrap()), vec![("b.bin".into(), false, 1500), ("c.txt".into(), false, 2)]);

        a.rename("/games/new/c.txt", "/games/new/d.txt").await.unwrap();
        assert!(a.rename("/games/new/zz", "/games/new/yy").await.unwrap_err().contains("File not found"));
        assert!(a.rename("/games/new/d.txt", "/games/new/e f.txt").await.unwrap_err().contains("e f.txt"));

        // download through ymodem -s
        let dir = std::env::temp_dir().join(format!("filestar-agon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("a.bin").display().to_string();
        let p = progress();
        a.download("/games/a.bin", &local, p.clone()).await.unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), (0..3000u32).map(|i| i as u8).collect::<Vec<_>>());
        assert_eq!(p.done(), 3000);
        let _ = std::fs::remove_dir_all(&dir);

        // a folder with a file in it: emptied first
        a.remove("/games/old", true).await.unwrap();
        a.remove("/games/new/d.txt", false).await.unwrap();
        assert_eq!(names(&a.list("/games").await.unwrap()), vec![("new".into(), true, 0), ("a.bin".into(), false, 3000)]);
        assert_eq!(names(&a.list("/games/new").await.unwrap()), vec![("b.bin".into(), false, 1500)]);

        a.close().await;
        drop(a);
        let (fs, typed) = mos.join().unwrap();
        assert!(typed.contains(&"dir -l /games".to_string()) && typed.contains(&"recv".to_string()) && typed.contains(&"ymodem -s a.bin".to_string()), "{typed:?}");
        assert!(typed.contains(&"delete /games/old/x.bin".to_string()) && typed.contains(&"delete /games/old".to_string()));
        assert!(!fs.contains_key("/games/old"));
    }

    #[tokio::test]
    async fn download_with_sendhex() {
        let mut fs = Fs::new();
        fs.insert("/games".into(), None);
        let big: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        fs.insert("/games/a.bin".into(), Some(big.clone()));
        fs.insert("/games/e f.txt".into(), Some(b"hi\r\n".to_vec()));
        fs.insert("/games/bad.bin".into(), Some(vec![1, 2, 3]));
        fs.insert("/autoexec.txt".into(), Some(vec![]));
        let (a, mos0) = console_agon_with(fs.clone(), false, false);
        let dir = std::env::temp_dir().join(format!("filestar-agon3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("x").display().to_string();

        // not installed, and no receiver to put it there: MOS says "Invalid command"
        let mut none = fs.clone();
        none.insert("/test-no-recv".into(), Some(vec![]));
        let (b, mos) = console_agon_with(none, false, false);
        let e = b.download("/games/a.bin", &local, progress()).await.unwrap_err();
        assert!(e.contains("sendhex") && e.contains("SD"), "{e}");
        b.close().await;
        drop(b);
        mos.join().unwrap();

        // not installed: FileStar puts its own in /bin and gets the file
        a.download("/games/e f.txt", &local, progress()).await.unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"hi\r\n");
        a.close().await;
        drop(a);
        let (got, _) = mos0.join().unwrap();
        assert_eq!(got.get("/bin/sendhex.bin").cloned().flatten().as_deref(), Some(KIT[1].1));

        fs.insert("/bin".into(), None);
        fs.insert("/bin/sendhex.bin".into(), Some(vec![0; 10]));
        let (a, mos) = console_agon_with(fs, false, false);
        let p = progress();
        a.download("/games/a.bin", &local, p.clone()).await.unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), big);
        assert_eq!(p.done(), 1000);
        a.download("/games/e f.txt", &local, progress()).await.unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"hi\r\n");
        a.download("/autoexec.txt", &local, progress()).await.unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"");
        let e = a.download("/games/none.bin", &local, progress()).await.unwrap_err();
        assert!(e.contains("cannot read /games/none.bin"), "{e}");
        let e = a.download("/games/bad.bin", &local, progress()).await.unwrap_err();
        assert!(e.contains("CRC"), "{e}");
        // the line still works after all that
        assert_eq!(names(&a.list("/games").await.unwrap()).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
        a.close().await;
        drop(a);
        let (fs, typed) = mos.join().unwrap();
        assert!(typed.contains(&"(sendhex) /games/a.bin".to_string()), "{typed:?}");
        // the fake one is old (no "sendhex: " line): FileStar put its own in /bin, once
        assert_eq!(fs.get("/bin/sendhex.bin").cloned().flatten().as_deref(), Some(KIT[1].1));
        assert_eq!(typed.iter().filter(|l| *l == "recv").count(), 1, "{typed:?}");
    }

    #[tokio::test]
    async fn settings_change_on_an_open_line() {
        let mut fs = Fs::new();
        fs.insert("/autoexec.txt".into(), Some(b"x".to_vec()));
        fs.insert("/bin".into(), None);
        fs.insert("/bin/sendhex.bin".into(), Some(vec![0; 10]));
        let (a, mos) = console_agon_with(fs, false, true);
        let local = std::env::temp_dir().join(format!("filestar-agon6-{}", std::process::id())).display().to_string();
        // ymodem -s is not installed
        assert!(a.download("/autoexec.txt", &local, progress()).await.is_err());
        let mut site = Site { agon_console: true, agon_ymodem_send: false, ..Default::default() };
        assert!(!a.update(&site));
        a.download("/autoexec.txt", &local, progress()).await.unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"x");
        site.agon_console = false;
        assert!(a.update(&site), "console mode needs a new connection");
        let _ = std::fs::remove_file(&local);
        a.close().await;
        drop(a);
        mos.join().unwrap();
    }

    #[tokio::test]
    async fn copy_on_the_agon() {
        let mut fs = Fs::new();
        fs.insert("/games".into(), None);
        fs.insert("/games/a.bin".into(), Some(vec![5; 300]));
        fs.insert("/other".into(), None);
        let (a, mos) = console_agon_with(fs, false, false);
        a.copy("/games/a.bin", "/other/a.bin").await.unwrap();
        assert!(a.copy("/games/a.bin", "/other/a.bin").await.unwrap_err().contains("/other/a.bin"));
        assert!(a.copy("/games/none.bin", "/other/none.bin").await.is_err());
        a.close().await;
        drop(a);
        let (fs, typed) = mos.join().unwrap();
        assert_eq!(fs.get("/other/a.bin").cloned().flatten(), Some(vec![5; 300]));
        assert!(!typed.iter().any(|l| l.starts_with("sendhex") || l == "recv"), "{typed:?}");
    }

    #[tokio::test]
    async fn kit_goes_to_bin_over_the_cable() {
        let mut fs = Fs::new();
        fs.insert("/games".into(), None);
        let (a, mos) = console_agon_with(fs, false, false);
        a.install_kit().await.unwrap();
        a.close().await;
        drop(a);
        let (fs, _) = mos.join().unwrap();
        for (n, b) in KIT {
            assert_eq!(fs.get(&format!("/bin/{n}")).cloned().flatten().as_deref(), Some(*b), "{n}");
        }
    }

    #[tokio::test]
    async fn ymodem_send_not_installed_types_no_c() {
        let mut fs = Fs::new();
        fs.insert("/autoexec.txt".into(), Some(b"x".to_vec()));
        let (a, mos) = console_agon_with(fs, false, true);
        let dir = std::env::temp_dir().join(format!("filestar-agon5-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let e = a.download("/autoexec.txt", &dir.join("x").display().to_string(), progress()).await.unwrap_err();
        assert!(e.contains("sendhex"), "{e}");
        // the line still works
        assert!(a.list("/").await.is_ok());
        let _ = std::fs::remove_dir_all(&dir);
        a.close().await;
        drop(a);
        let (_, typed) = mos.join().unwrap();
        assert!(!typed.iter().any(|l| l.contains('C')), "{typed:?}");
    }

    #[tokio::test]
    async fn a_running_program_gets_no_commands() {
        let mut fs = Fs::new();
        fs.insert("/games".into(), None);
        fs.insert("/games/game.bin".into(), Some(vec![0; 10]));
        let (a, mos) = console_agon(fs, false);
        let wait_prompt = |a: &Agon| {
            let end = Instant::now() + Duration::from_secs(3);
            while a.running() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            !a.running()
        };
        assert!(!a.running());
        a.run("/games/game.bin", "-x 1").await.unwrap();
        assert!(a.running());
        std::thread::sleep(Duration::from_millis(100));
        assert!(a.running(), "the echo is not the prompt");
        let e = a.list("/games").await.unwrap_err();
        assert_eq!(e, running_message());
        assert!(a.run("/games/game.bin", "").await.is_err());
        // typed in the Console window: goes to the program
        a.type_line("y").unwrap();
        a.key("escape").unwrap();
        assert!(wait_prompt(&a), "the prompt is back");
        assert_eq!(names(&a.list("/games").await.unwrap()).len(), 1);
        // a command typed in the Console window: busy until its prompt
        a.type_line("cd /games").unwrap();
        assert!(wait_prompt(&a));
        assert!(a.key("ctrl-z").is_err());
        a.close().await;
        drop(a);
        let (_, typed) = mos.join().unwrap();
        assert!(typed.contains(&"game -x 1".to_string()), "{typed:?}");
        assert!(typed.contains(&"(to game.bin) y".to_string()) || typed.contains(&"(to game) y".to_string()), "{typed:?}");
    }

    #[test]
    fn run_lines_of_mos() {
        assert_eq!(run_lines("/games/fps.bin", ""), vec!["fps"]);
        assert_eq!(run_lines("/games/fps.bin", "-a 1"), vec!["fps -a 1"]);
        assert_eq!(run_lines("/games/FPS.BIN", ""), vec!["FPS"]);
        // would be a MOS command (or an abbreviation): loaded, then run
        assert_eq!(run_lines("/x/copy.bin", "a"), vec!["load copy.bin", "run"]);
        assert_eq!(run_lines("/x/a.b.bin", ""), vec!["load a.b.bin", "run"]);
    }

    #[test]
    fn busy_ends_at_the_prompt() {
        let b = Busy::default();
        assert!(!b.saw(b"/x *"));
        b.start();
        assert!(!b.saw(b"game\r\nHello *\r\n"));
        assert!(!b.saw(b"/lz80n/exa"));
        assert!(b.saw(b"mples *\x17"));
        assert!(!b.running.load(Ordering::SeqCst));
    }

    #[test]
    fn crc32_of_zlib() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(unhex("00FFa5"), Some(vec![0, 255, 0xA5]));
        assert_eq!(unhex("0"), None);
        assert_eq!(unhex("zz"), None);
    }

    #[tokio::test]
    async fn download_survives_a_repeated_header() {
        let mut fs = Fs::new();
        fs.insert("/games".into(), None);
        fs.insert("/games/s.bin".into(), Some(vec![0x1A; 1024 + 200]));
        let (a, _mos) = console_agon(fs, true);
        let dir = std::env::temp_dir().join(format!("filestar-agon2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("s.bin").display().to_string();
        a.download("/games/s.bin", &local, progress()).await.unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), vec![0x1A; 1224]);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(a.download("/games/none.bin", &local, progress()).await.is_err());
    }

    #[tokio::test]
    async fn no_prompt_is_a_clear_error() {
        let (ours, _silent) = pipe();
        let cfg = Config { port: "fake".into(), home: "/".into(), receiver: "recv".into(), console: true, ymodem_send: false };
        let mut a = Agon::with_link(Box::new(ours), cfg, Arc::new(Log::new(None, "s".into())));
        a.timing = quick();
        *a.opened.lock().unwrap() = Instant::now() - BOOT_TIME;
        let e = a.list("/").await.unwrap_err();
        assert!(e.contains("VDU 23 0 254 1"), "{e}");
        assert!(a.download("/x", "/tmp/x", progress()).await.is_err()); // no ymodem -s set
    }

    #[tokio::test]
    async fn without_console_mode_it_only_sends() {
        let (ours, theirs) = pipe();
        let rx = std::thread::spawn(move || {
            let mut l = theirs;
            let r = fake_receiver(&mut l, Behaviour::default());
            (r, l) // the line stays open (the VDP goes on printing)
        });
        let cfg = Config { port: "fake".into(), home: "/games".into(), receiver: "recv".into(), console: false, ymodem_send: true };
        let mut a = Agon::with_link(Box::new(ours), cfg, Arc::new(Log::new(None, "s".into())));
        a.timing = quick();
        *a.opened.lock().unwrap() = Instant::now() - BOOT_TIME;
        let p = progress();
        let files = vec![Outgoing { remote: "/games/a.bin".into(), data: vec![9; 1500] }, Outgoing { remote: "/games/sub/b.bin".into(), data: vec![8; 3] }];
        a.send(files, p.clone()).await.unwrap();
        assert_eq!(p.done(), 1503);
        let ((got, ended), _line) = rx.join().unwrap();
        assert!(ended);
        assert_eq!(got.iter().map(|(n, d)| (n.as_str(), d.len())).collect::<Vec<_>>(), vec![("a.bin", 1500), ("sub/b.bin", 3)]);
        let l = a.list("/games").await.unwrap();
        assert_eq!(l.iter().map(|e| (e.name.as_str(), e.dir)).collect::<Vec<_>>(), vec![("sub", true), ("a.bin", false)]);
        assert_eq!(a.list("/games/sub").await.unwrap()[0].size, 3);
        assert!(a.mkdir("/games/x").await.unwrap_err().contains("VDU 23 0 254 1"));
        assert!(a.remove("/games/a.bin", false).await.unwrap_err().contains("autoexec.txt"));
        assert!(a.download("/games/a.bin", "/tmp/x", progress()).await.is_err());
        assert!(a.send(vec![Outgoing { remote: "/games/e".into(), data: vec![] }], p).await.is_err());
        a.close().await;
    }
}
