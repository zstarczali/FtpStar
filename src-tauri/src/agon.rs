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
//! a key press and the eZ80's text comes back: FtpStar then types `cd`,
//! `mkdir` and the receiver command itself, and shows the Agon's output.

use crate::settings::{tr, Site};
use crate::xfer::{sort_entries, Entry, Progress, CANCELLED};
use serde::Serialize;
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
        loop {
            if (self.cancel)() {
                return Err(Fail::Cancelled);
            }
            let now = Instant::now();
            if now >= end {
                return Err(Fail::NoReceiver);
            }
            let Some(b) = self.byte(end.min(now + Duration::from_millis(100)))? else { continue };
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

fn open_port(name: &str) -> Result<SerialLink, String> {
    let port = serialport::new(name, BAUD)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .flow_control(serialport::FlowControl::None)
        .timeout(Duration::from_millis(30))
        // a DTR / RTS change may reset the ESP32 of the VDP
        .dtr_on_open(false)
        .open()
        .map_err(|e| match e.kind() {
            serialport::ErrorKind::NoDevice => tr(&format!("A soros port nem érhető el: {name} ({e})"), &format!("The serial port is not available: {name} ({e})")),
            _ if e.to_string().to_lowercase().contains("busy") || e.to_string().to_lowercase().contains("denied") => tr(
                &format!("A soros portot ({name}) egy másik program használja: zárd be (terminál, másik küldő), és kapcsolódj újra. ({e})"),
                &format!("Another program holds the serial port ({name}): close it (terminal, other sender) and connect again. ({e})"),
            ),
            _ => format!("{name}: {e}"),
        })?;
    let mut link = SerialLink(port);
    let _ = link.0.write_data_terminal_ready(false);
    let _ = link.0.write_request_to_send(false);
    Ok(link)
}

// ───────────────────────────── the connection ─────────────────────────────

/// After opening the port, what a reset VDP prints is thrown away until then.
const BOOT_TIME: Duration = Duration::from_secs(3);

pub struct Agon {
    link: Arc<Mutex<Box<dyn Link>>>,
    port: String,
    home: String,
    receiver: String,
    console: bool,
    opened: Instant,
    /// files sent in this session: full path, size, time
    sent: Mutex<Vec<(String, u64, i64)>>,
    /// folders made in this session: full path, typed with `mkdir` yet
    dirs: Mutex<Vec<(String, bool)>>,
    log: Arc<Log>,
    stop: Arc<AtomicBool>,
    pub timing: Timing,
}

/// A file to send: on this computer (already read) and its path on the Agon.
pub struct Outgoing {
    pub remote: String,
    pub data: Vec<u8>,
}

/// The name in block 0: the path under the target folder (the receiver runs in
/// it), or the full path when it is outside.
pub fn agon_name(home: &str, remote: &str) -> String {
    let h = home.trim_end_matches('/');
    match remote.strip_prefix(h).and_then(|r| r.strip_prefix('/')) {
        Some(rel) if !rel.is_empty() => rel.to_string(),
        _ => remote.to_string(),
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn send_only() -> String {
    tr(
        "Az Agon csak fogad: a fájlok küldhetők rá, de az SD kártyán lévők nem listázhatók, tölthetők le, nevezhetők át és törölhetők innen.",
        "The Agon is a send-only target: files can be sent to it, but the files on its SD card cannot be listed, downloaded, renamed or deleted from here.",
    )
}

impl Agon {
    /// Opens the port and keeps reading it in the background (the console text).
    pub async fn open(site: &Site, app: Option<tauri::AppHandle>, session: String) -> Result<(Self, String), String> {
        let port = pick_port(site)?;
        let p = port.clone();
        let link = tokio::task::spawn_blocking(move || open_port(&p)).await.map_err(|e| e.to_string())??;
        let home = match site.remote_dir.trim().trim_end_matches('/') {
            "" => "/".to_string(),
            d if d.starts_with('/') => d.to_string(),
            d => format!("/{d}"),
        };
        let receiver = match site.agon_receiver.trim() {
            "" => "recv".to_string(),
            r => r.to_string(),
        };
        let a = Self::with_link(Box::new(link), port, home.clone(), receiver, site.agon_console, Arc::new(Log::new(app, session)));
        a.log.push_text(&tr(&format!("[FtpStar] {} megnyitva, 115200 8N1\n", a.port), &format!("[FtpStar] {} open, 115200 8N1\n", a.port)));
        Ok((a, home))
    }

    pub fn with_link(link: Box<dyn Link>, port: String, home: String, receiver: String, console: bool, log: Arc<Log>) -> Self {
        let a = Self {
            link: Arc::new(Mutex::new(link)),
            port,
            home,
            receiver,
            console,
            opened: Instant::now(),
            sent: Mutex::new(vec![]),
            dirs: Mutex::new(vec![]),
            log,
            stop: Arc::new(AtomicBool::new(false)),
            timing: Timing::default(),
        };
        a.monitor();
        a
    }

    /// Logs what the Agon sends while no transfer is running.
    fn monitor(&self) {
        let (link, log, stop) = (self.link.clone(), self.log.clone(), self.stop.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while !stop.load(Ordering::Relaxed) {
                let r = match link.lock() {
                    Ok(mut l) => l.read(&mut buf),
                    Err(_) => break,
                };
                match r {
                    Ok(n) => log.push(&buf[..n]),
                    Err(e) => {
                        log.push_text(&format!("\n[FtpStar] {e}\n"));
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

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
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
        for (p, _) in self.dirs.lock().unwrap().iter() {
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

    /// Remembered; in console mode it is made with `mkdir` before the next batch.
    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        let p = path.trim_end_matches('/').to_string();
        let mut d = self.dirs.lock().unwrap();
        if !d.iter().any(|(x, _)| *x == p) {
            d.push((p, false));
        }
        if self.console {
            Ok(())
        } else {
            Err(tr("Az Agonon a mappát kézzel kell létrehozni (vagy kapcsold be a konzol módot).", "Create the folder on the Agon by hand (or switch console mode on)."))
        }
    }

    pub async fn upload(&self, local: &str, remote: &str, p: Progress) -> Result<(), String> {
        let data = tokio::fs::read(local).await.map_err(|e| format!("{local}: {e}"))?;
        self.send(vec![Outgoing { remote: remote.into(), data }], p).await
    }

    /// Sends the files as one YMODEM batch.
    pub async fn send(&self, files: Vec<Outgoing>, p: Progress) -> Result<(), String> {
        let mut batch = vec![];
        for f in files {
            let name = agon_name(&self.home, &f.remote);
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
        let (link, log, t) = (self.link.clone(), self.log.clone(), self.timing);
        let (console, receiver, home, opened) = (self.console, self.receiver.clone(), self.home.clone(), self.opened);
        let mkdirs: Vec<String> = self.dirs.lock().unwrap().iter().filter(|(_, made)| !made).map(|(d, _)| agon_name(&home, d)).collect();
        let pp = p.clone();
        let r = tokio::task::spawn_blocking(move || -> Result<(), Fail> {
            // the VDP may have been reset by the opening of the port
            if let Some(left) = BOOT_TIME.checked_sub(opened.elapsed()) {
                std::thread::sleep(left);
            }
            let mut guard = link.lock().map_err(|_| Fail::Io("lock".into()))?;
            let l: &mut dyn Link = &mut **guard;
            let logf = |b: &[u8]| log.push(b);
            let cancel = || pp.cancelled();
            let mut s = Sender::new(l, t, &logf, &cancel);
            if console {
                s.settle(Duration::from_millis(300), Duration::from_secs(3))?;
                if home != "/" {
                    s.type_line(&format!("cd {home}"), true)?;
                }
                for d in &mkdirs {
                    s.type_line(&format!("mkdir {d}"), true)?;
                }
                log.push_text(&format!("\n[FtpStar] {receiver}\n"));
                s.type_line(&receiver, false)?;
            } else {
                s.link.clear_input();
                log.push_text(&tr(&format!("\n[FtpStar] várakozás a fogadóra ({receiver})…\n"), &format!("\n[FtpStar] waiting for the receiver ({receiver})…\n")));
            }
            let mut add = |n: u64| {
                let _ = pp.add(n);
            };
            s.send_batch(&files, &mut add)?;
            log.push_text(&tr("\n[FtpStar] elküldve; az Agon most írja a fájlokat az SD kártyára\n", "\n[FtpStar] sent; the Agon now writes the files to the SD card\n"));
            // the VDP has the files in its memory and hands them to the eZ80 now:
            // nothing may be typed meanwhile (it would be a byte of a file)
            s.drain(Duration::from_secs(3) + Duration::from_millis(total / 20))?;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?;
        if let Err(e) = r {
            self.log.push_text(&format!("\n[FtpStar] {}\n", e.message(&self.port, &self.receiver, self.console)));
            return Err(e.message(&self.port, &self.receiver, self.console));
        }
        if self.console {
            for d in self.dirs.lock().unwrap().iter_mut() {
                d.1 = true;
            }
        }
        let mut sent = self.sent.lock().unwrap();
        for (remote, size) in record {
            sent.retain(|(p, _, _)| *p != remote);
            sent.push((remote, size, now_secs()));
        }
        Ok(())
    }

    /// A command line typed on the Agon (console mode).
    pub fn type_line(&self, line: &str) -> Result<(), String> {
        if !self.console {
            return Err(tr("Ehhez kapcsold be a konzol módot az oldal beállításaiban.", "Switch console mode on in the site's settings for this."));
        }
        // the reader of the console text lets go of the port every few ms; a transfer holds it
        let end = Instant::now() + Duration::from_millis(300);
        loop {
            if let Ok(mut l) = self.link.try_lock() {
                return l.write(&keys(line)).map_err(|e| e.to_string());
            }
            if Instant::now() >= end {
                return Err(tr("Épp átvitel fut az Agonra.", "A transfer to the Agon is running."));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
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

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
pub mod tests {
    use super::*;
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
    fn fake_receiver(mut l: Pipe, b: Behaviour) -> (Vec<(String, Vec<u8>)>, bool) {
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
                        // the line stays open (the VDP goes on printing)
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_secs(10));
                            drop(l);
                        });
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
        let rx = std::thread::spawn(move || fake_receiver(theirs, b));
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

    #[tokio::test]
    async fn console_mode_types_the_commands() {
        let (ours, mut theirs) = pipe();
        // MOS at its prompt: echoes the key presses and prints a prompt after Enter
        let rx = std::thread::spawn(move || {
            let mut typed = vec![];
            while !typed.ends_with(b"recv\r") {
                let Some(b) = theirs.get(Duration::from_secs(10)) else { return (typed, vec![], false) };
                typed.push(b);
                theirs.write(&[b]).unwrap();
                if b == b'\r' {
                    theirs.write(b"\nCard A:/games *").unwrap();
                }
            }
            theirs.write(b"\nrecv: Copyright C\r\n").unwrap();
            let (files, ended) = fake_receiver(theirs, Behaviour::default());
            (typed, files, ended)
        });
        let mut a = Agon::with_link(Box::new(ours), "fake".into(), "/games".into(), "recv".into(), true, Arc::new(Log::new(None, "s".into())));
        a.timing = quick();
        a.opened = Instant::now() - BOOT_TIME;
        a.mkdir("/games/sub").await.unwrap();
        let p = Progress::new(None, String::new(), 0, Arc::new(AtomicBool::new(false)));
        a.send(vec![Outgoing { remote: "/games/sub/b.bin".into(), data: vec![0x1A; 30] }], p).await.unwrap();
        let (typed, files, ended) = rx.join().unwrap();
        assert_eq!(typed, b"cd /games\rmkdir sub\rrecv\r");
        assert!(ended);
        assert_eq!(files, vec![("sub/b.bin".to_string(), vec![0x1A; 30])]);
        assert!(a.log_text().contains("Card A:/games *"), "{}", a.log_text());
        a.close().await;
    }

    #[tokio::test]
    async fn session_lists_what_was_sent() {
        let (ours, theirs) = pipe();
        let rx = std::thread::spawn(move || fake_receiver(theirs, Behaviour::default()));
        let mut a = Agon::with_link(Box::new(ours), "fake".into(), "/games".into(), "recv".into(), false, Arc::new(Log::new(None, "s".into())));
        a.timing = quick();
        a.opened = Instant::now() - BOOT_TIME;
        let p = Progress::new(None, String::new(), 0, Arc::new(AtomicBool::new(false)));
        let files = vec![Outgoing { remote: "/games/a.bin".into(), data: vec![9; 1500] }, Outgoing { remote: "/games/sub/b.bin".into(), data: vec![8; 3] }];
        // shortened: the drain after the batch waits 3 s for the Agon to write
        a.send(files, p.clone()).await.unwrap();
        assert_eq!(p.done(), 1503);
        let (got, ended) = rx.join().unwrap();
        assert!(ended);
        assert_eq!(got.iter().map(|(n, d)| (n.as_str(), d.len())).collect::<Vec<_>>(), vec![("a.bin", 1500), ("sub/b.bin", 3)]);
        let l = a.list("/games").await.unwrap();
        assert_eq!(l.iter().map(|e| (e.name.as_str(), e.dir)).collect::<Vec<_>>(), vec![("sub", true), ("a.bin", false)]);
        assert_eq!(a.list("/games/sub").await.unwrap()[0].size, 3);
        assert!(a.mkdir("/games/x").await.is_err()); // no console mode: made by hand
        assert!(a.send(vec![Outgoing { remote: "/games/e".into(), data: vec![] }], p).await.is_err());
        a.close().await;
    }
}
