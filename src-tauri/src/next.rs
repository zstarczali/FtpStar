//! A real ZX Spectrum Next over its own Wi-Fi: the PC half of the "Remote
//! Explorer" protocol of the `.sync5` dot command (ZX-Next-Unite by Julien
//! Clauzel, MIT; it grew out of Jari Komppa's NextSync).
//!
//! The Next is the one that calls: `.sync5 <this computer's address>` opens a
//! TCP connection to port 2048 here and says `Listen`. Then it polls. Every
//! `Poll` is answered with exactly one frame, a command or `I` (idle), and the
//! Next pushes the command's reply in frames that are each acknowledged.
//!
//! The Next's own words are raw text (`Poll`, `Get`, `Retry`…); everything
//! else is a frame: [total, 2 bytes big-endian][payload][c0][c1][number], where
//! total = payload + 5, c0 is the running XOR of the payload and c1 the sum of
//! the c0 values.

use crate::settings::{tr, Site};
use crate::xfer::{join, sort_entries, Entry, Progress, CANCELLED};
use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch, Notify};

/// The port is fixed in the dot command.
pub const PORT: u16 = 2048;
/// Every listener takes blocks of this size; `ask_ident` may allow more.
const SMALL_BLOCK: usize = 512;
/// The Next's command buffer: opcode + 254 bytes.
const MAX_PATH: usize = 254;
const MAX_FRAME: usize = 4096;
/// Between two blocks of a reply (the SD card may be slow to answer).
const REPLY_WAIT: Duration = Duration::from_secs(60);
/// The Next polls about once a second; no sign of it for this long means it is
/// off, or somebody is in its NMI menu.
const SILENT: Duration = Duration::from_secs(30);
/// The connection is given up after this much silence.
const GONE: Duration = Duration::from_secs(600);
/// Right after a command its poll is held back this long, so that the next
/// command of a series (many small files) does not wait for the idle pause of
/// the Next. Its own receive timeout is several times longer.
const HOLD: Duration = Duration::from_millis(200);

// ───────────────────────────── frames ─────────────────────────────

fn checksums(data: &[u8]) -> (u8, u8) {
    data.iter().fold((0u8, 0u8), |(c0, c1), b| {
        let c0 = c0 ^ b;
        (c0, c1.wrapping_add(c0))
    })
}

fn frame(payload: &[u8], number: u8) -> Vec<u8> {
    let total = payload.len() + 5;
    let (c0, c1) = checksums(payload);
    let mut f = Vec::with_capacity(total);
    f.extend((total as u16).to_be_bytes());
    f.extend(payload);
    f.extend([c0, c1, number]);
    f
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Word {
    Listen,
    Poll,
    Get,
    Retry,
    Restart,
    Bye,
}

const WORDS: &[(&[u8], Word)] = &[
    (b"Listen", Word::Listen),
    (b"Poll", Word::Poll),
    (b"Get", Word::Get),
    (b"Gee", Word::Get),
    (b"Retry", Word::Retry),
    (b"Restart", Word::Restart),
    (b"Bye", Word::Bye),
];

#[derive(Debug)]
enum Token {
    Word(Word),
    Frame { payload: Vec<u8>, number: u8 },
    /// a frame with a wrong checksum
    Bad,
    /// not a word of this protocol (an old dot command, noise)
    Junk,
}

/// Why a command did not work: the connection is still good, or it is not.
enum Fail {
    Op(String),
    Link(String),
}

fn lost() -> String {
    tr("Megszakadt a kapcsolat a Nexttel.", "The connection to the Next was lost.")
}

struct Wire {
    rd: BufReader<OwnedReadHalf>,
    wr: OwnedWriteHalf,
    heard: Arc<AtomicU64>,
}

impl Wire {
    fn new(s: TcpStream, heard: Arc<AtomicU64>) -> Self {
        let _ = s.set_nodelay(true);
        let (rd, wr) = s.into_split();
        Self { rd: BufReader::new(rd), wr, heard }
    }

    async fn send(&mut self, payload: &[u8], number: u8) -> Result<(), Fail> {
        self.wr.write_all(&frame(payload, number)).await.map_err(|_| Fail::Link(lost()))
    }

    async fn token(&mut self, wait: Duration) -> Result<Token, Fail> {
        let t = tokio::time::timeout(wait, self.read_token()).await.map_err(|_| {
            Fail::Link(tr("A Next nem válaszol.", "The Next does not answer."))
        })?;
        let t = t.map_err(|_| Fail::Link(lost()))?;
        self.heard.store(now(), Ordering::Relaxed);
        Ok(t)
    }

    async fn read_token(&mut self) -> std::io::Result<Token> {
        let first = self.rd.read_u8().await?;
        if (first as usize) << 8 <= MAX_FRAME {
            let total = (first as usize) << 8 | self.rd.read_u8().await? as usize;
            if !(5..=MAX_FRAME).contains(&total) {
                self.drop_buffered().await?;
                return Ok(Token::Junk);
            }
            let mut b = vec![0; total - 2];
            self.rd.read_exact(&mut b).await?;
            let n = total - 5;
            let ok = checksums(&b[..n]) == (b[n], b[n + 1]);
            let number = b[n + 2];
            b.truncate(n);
            return Ok(if ok { Token::Frame { payload: b, number } } else { Token::Bad });
        }
        // a word, letter by letter: no word is the start of another one
        let mut w = vec![first];
        loop {
            if let Some((_, k)) = WORDS.iter().find(|(t, _)| *t == w.as_slice()) {
                return Ok(Token::Word(*k));
            }
            if !WORDS.iter().any(|(t, _)| t.starts_with(&w)) {
                self.drop_buffered().await?;
                return Ok(Token::Junk);
            }
            w.push(self.rd.read_u8().await?);
        }
    }

    /// The rest of what cannot be understood.
    async fn drop_buffered(&mut self) -> std::io::Result<()> {
        let n = self.rd.buffer().len();
        self.rd.consume(n);
        Ok(())
    }
}

/// Milliseconds since the program started.
fn now() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

// ───────────────────────────── commands ─────────────────────────────

enum Op {
    List(String),
    /// one opcode with its argument, answered with one O / F block
    Simple { code: u8, arg: Vec<u8>, what: String },
    Get { remote: String, local: String, p: Progress },
    Put { local: String, remote: String, p: Progress },
}

const WAITING: u8 = 0;
const TAKEN: u8 = 1;
const DROPPED: u8 = 2;

struct Cmd {
    op: Op,
    /// WAITING until the Next's poll takes it, or the caller drops it
    state: Arc<AtomicU8>,
    reply: oneshot::Sender<Result<Vec<Entry>, String>>,
}

/// What the Next said about itself ("sync", 5.9.20).
#[derive(Clone, Default)]
struct Ident {
    kind: String,
    version: String,
}

impl Ident {
    /// The .sync5 dot command at this version or later.
    fn dot(&self, min: (u32, u32, u32)) -> bool {
        let mut v = self.version.trim().split('.').map(|x| x.parse::<u32>().unwrap_or(0));
        let v = (v.next().unwrap_or(0), v.next().unwrap_or(0), v.next().unwrap_or(0));
        self.kind == "sync" && v >= min
    }
}

/// The reason behind an `F` answer.
fn refusal(payload: &[u8], what: &str) -> String {
    match payload.get(1..4) {
        Some(b"DRV") => tr(&format!("{what}: nincs ilyen meghajtó a Nexten"), &format!("{what}: no such drive on the Next")),
        Some(b"OSP") => tr(&format!("{what}: a Next rendszervédelme nem engedi"), &format!("{what}: blocked by the Next's OS protection")),
        Some(b"BRK") => tr(&format!("{what}: megszakítva a Nexten (BREAK)"), &format!("{what}: stopped on the Next (BREAK)")),
        _ => tr(&format!("{what}: a Next nem tudta végrehajtani"), &format!("{what}: failed on the Next")),
    }
}

/// The packed entries of a `D` block: flags, size (4 bytes), name length, name.
fn parse_entries(mut b: &[u8], out: &mut Vec<Entry>) {
    while b.len() >= 6 {
        let n = b[5] as usize;
        let Some(name) = b.get(6..6 + n) else { return };
        let name = String::from_utf8_lossy(name).into_owned();
        let dir = b[0] & 1 != 0;
        // names end up in local paths: nothing that could leave the target folder
        if !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':', '\0']) {
            out.push(Entry { name, dir, size: if dir { 0 } else { u32::from_le_bytes([b[1], b[2], b[3], b[4]]) as u64 }, mtime: None, perms: None, link: false });
        }
        b = &b[6 + n..];
    }
}

// ───────────────────────────── one connected Next ─────────────────────────────

struct Link {
    w: Wire,
    ident: Ident,
    block: usize,
    /// a poll came instead of what was expected: it still wants its answer
    polled: bool,
}

/// What came in reply to a command.
enum Reply {
    Block(Vec<u8>, u8),
    /// The Next polls again: it never got the command (or does not know it)
    Unheard,
}

impl Link {
    /// The next block of a reply, not acknowledged yet. A block that was seen
    /// already is acknowledged again, a damaged one is asked for again.
    async fn block(&mut self, expected: u8, polls: &mut u8) -> Result<Reply, Fail> {
        loop {
            match self.w.token(REPLY_WAIT).await? {
                Token::Frame { payload, number } if number == expected => return Ok(Reply::Block(payload, number)),
                Token::Frame { number, .. } if number == expected.wrapping_sub(1) => self.w.send(b"Ok", number).await?,
                Token::Frame { number, .. } => {
                    self.w.send(b"Err seq", number).await?;
                    return Err(Fail::Op(tr("Hibás sorrendű válasz a Nexttől, próbáld újra.", "An out-of-order answer from the Next, try again.")));
                }
                Token::Bad => self.w.send(b"Resend", expected).await?,
                Token::Word(Word::Poll) if *polls > 0 => {
                    *polls -= 1; // it polled before the command got there: the answer still comes
                }
                Token::Word(Word::Poll) => {
                    self.polled = true;
                    return Ok(Reply::Unheard);
                }
                Token::Word(Word::Bye) => {
                    let _ = self.w.send(b"Later", 0).await;
                    return Err(Fail::Link(lost()));
                }
                Token::Word(_) | Token::Junk => {}
            }
        }
    }

    /// One command with one block as its answer. `None`: the Next did not hear it.
    async fn ask(&mut self, cmd: &[u8], mut polls: u8) -> Result<Option<Vec<u8>>, Fail> {
        self.w.send(cmd, 0).await?;
        match self.block(0, &mut polls).await? {
            Reply::Block(p, n) => {
                self.w.send(b"Ok", n).await?;
                Ok(Some(p))
            }
            Reply::Unheard => Ok(None),
        }
    }

    /// Waits for the poll that lets the next command go.
    async fn poll(&mut self) -> Result<(), Fail> {
        if std::mem::take(&mut self.polled) {
            return Ok(());
        }
        loop {
            match self.w.token(GONE).await? {
                Token::Word(Word::Poll) => return Ok(()),
                Token::Word(Word::Bye) => {
                    let _ = self.w.send(b"Later", 0).await;
                    return Err(Fail::Link(tr("A Nexten kiléptek a .sync5-ből.", "The .sync5 command was stopped on the Next.")));
                }
                // a late status block (the end of a stopped transfer)
                Token::Frame { number, .. } => self.w.send(b"Ok", number).await?,
                // the end of an old transfer, or noise: the Next goes on polling
                Token::Bad | Token::Junk | Token::Word(_) => self.w.send(b"I", 0).await?,
            }
        }
    }

    /// Who is there, and how large blocks it takes. Old versions do not know the question.
    async fn ask_ident(&mut self) -> Result<(), Fail> {
        self.poll().await?;
        if let Some(p) = self.ask(b"Y", 0).await? {
            if let Some(rest) = p.strip_prefix(b"O") {
                let s = String::from_utf8_lossy(rest).into_owned();
                let (kind, version) = s.split_once('\0').unwrap_or((&s, ""));
                self.ident = Ident { kind: kind.into(), version: version.into() };
            }
        }
        if self.ident.dot((5, 9, 20)) {
            self.poll().await?;
            // "2" (x 512 bytes) when the board has flow control on its Wi-Fi line
            if self.ask(b"Yblock2", 0).await?.as_deref() == Some(b"O2") {
                self.block = 2 * SMALL_BLOCK;
            }
        }
        Ok(())
    }

    /// Runs a command; the poll it answers has just come.
    async fn run(&mut self, op: &Op) -> Result<Vec<Entry>, Fail> {
        match op {
            Op::List(path) => self.list(path).await,
            Op::Simple { code, arg, what } => {
                let cmd = [&[*code], arg.as_slice()].concat();
                match self.ask(&cmd, 1).await? {
                    Some(p) if p.first() == Some(&b'O') => Ok(vec![]),
                    Some(p) => Err(Fail::Op(refusal(&p, what))),
                    None => Err(Fail::Op(unheard())),
                }
            }
            Op::Get { remote, local, p } => {
                let r = self.get(remote, local, p).await;
                if r.is_err() {
                    let _ = tokio::fs::remove_file(local).await;
                }
                r.map(|_| vec![])
            }
            Op::Put { local, remote, p } => self.put(local, remote, p).await.map(|_| vec![]),
        }
    }

    async fn list(&mut self, path: &str) -> Result<Vec<Entry>, Fail> {
        let cmd = [b"L", path.as_bytes()].concat();
        let mut again = true;
        'send: loop {
            self.w.send(&cmd, 0).await?;
            let mut out = vec![];
            let mut polls = 1;
            for i in 0u32.. {
                match self.block(i as u8, &mut polls).await? {
                    Reply::Unheard if again && i == 0 => {
                        // a listing changes nothing: ask for it once more
                        again = false;
                        self.poll().await?;
                        continue 'send;
                    }
                    Reply::Unheard => return Err(Fail::Op(unheard())),
                    Reply::Block(p, n) => {
                        self.w.send(b"Ok", n).await?;
                        match p.first() {
                            Some(b'D') => parse_entries(&p[1..], &mut out),
                            Some(b'E') => {
                                sort_entries(&mut out);
                                return Ok(out);
                            }
                            Some(b'F') => return Err(Fail::Op(refusal(&p, path))),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    /// `N` (size, name), `D` blocks, `E`; the whole reply ends with `B`.
    async fn get(&mut self, remote: &str, local: &str, p: &Progress) -> Result<(), Fail> {
        let mut file = tokio::fs::File::create(local).await.map_err(|e| Fail::Op(format!("{local}: {e}")));
        self.w.send(&[b"G", remote.as_bytes()].concat(), 0).await?;
        let mut polls = 1;
        let (mut files, mut done, mut size, mut got) = (0u32, false, 0u64, 0u64);
        let mut stop: Option<String> = match &file {
            Err(Fail::Op(e)) => Some(e.clone()),
            _ => None,
        };
        let mut expected = 0u8;
        loop {
            let (b, n) = match self.block(expected, &mut polls).await? {
                Reply::Block(b, n) => (b, n),
                Reply::Unheard => return Err(Fail::Op(stop.unwrap_or_else(unheard))),
            };
            if stop.is_none() && p.cancelled() {
                stop = Some(CANCELLED.into());
            }
            if b.first() == Some(&b'B') {
                self.w.send(b"Ok", n).await?;
                if stop.is_none() && b.get(1..4) == Some(b"BRK") {
                    stop = Some(refusal(&b, remote));
                }
                break;
            }
            if stop.is_none() {
                match b.first() {
                    Some(b'N') => {
                        files += 1;
                        // zero: an older version, which does not tell the size
                        size = b.get(1..5).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as u64).unwrap_or(0);
                        if files > 1 {
                            stop = Some(tr(&format!("{remote}: ez egy mappa"), &format!("{remote}: this is a folder")));
                        } else if size > 0 {
                            p.set_total(size);
                        }
                    }
                    Some(b'D') if files == 1 && !done => {
                        got += b.len() as u64 - 1;
                        if let Ok(f) = &mut file {
                            if let Err(e) = f.write_all(&b[1..]).await {
                                stop = Some(format!("{local}: {e}"));
                            }
                        }
                        let _ = p.add(b.len() as u64 - 1); // a stop is seen at the next block
                    }
                    Some(b'E') => done = true,
                    Some(b'F') => stop = Some(refusal(&b, remote)),
                    _ => {}
                }
            }
            if stop.is_some() && b.first() != Some(&b'F') {
                // anything but Ok makes the Next give the file up; it ends with a `B` of the same number
                self.w.send(b"Abort", n).await?;
            } else {
                self.w.send(b"Ok", n).await?;
                expected = expected.wrapping_add(1);
            }
        }
        if let Some(e) = stop {
            return Err(Fail::Op(e));
        }
        if files == 0 {
            return Err(Fail::Op(tr(&format!("{remote}: a fájl nem nyitható meg a Nexten"), &format!("{remote}: the file cannot be opened on the Next"))));
        }
        if !done || (size > 0 && size != got) {
            return Err(Fail::Op(tr(&format!("{remote}: a fájl nem érkezett meg teljesen"), &format!("{remote}: the file did not arrive completely"))));
        }
        if let Ok(f) = &mut file {
            f.flush().await.map_err(|e| Fail::Op(format!("{local}: {e}")))?;
        }
        Ok(())
    }

    /// The Next pulls the file block by block (`Get`), asks for a damaged one
    /// again (`Retry`), or for the whole file (`Restart`); an empty block is
    /// the end of it. It polls when the file is closed, and sends `F` when it
    /// could not be written.
    async fn put(&mut self, local: &str, remote: &str, p: &Progress) -> Result<(), Fail> {
        let open = async {
            let f = tokio::fs::File::open(local).await?;
            let n = f.metadata().await?.len();
            Ok::<_, std::io::Error>((f, n))
        };
        let (mut file, size) = match open.await {
            Ok(x) => x,
            Err(e) => {
                self.w.send(b"I", 0).await?;
                return Err(Fail::Op(format!("{local}: {e}")));
            }
        };
        if size > u32::MAX as u64 {
            self.w.send(b"I", 0).await?;
            return Err(Fail::Op(tr("4 GB-nál nagyobb fájl nem fér a FAT kártyára.", "A file over 4 GB does not fit on the FAT card.")));
        }
        p.set_total(size);
        let mut cmd = [b"P", remote.as_bytes()].concat();
        // the size, for the percentage on the Next's screen
        if self.ident.dot((5, 9, 17)) && remote.len() + 9 <= MAX_PATH {
            cmd.extend(format!("\0{size:08X}").bytes());
        }
        self.w.send(&cmd, 0).await?;

        let mut last: Vec<u8> = vec![];
        // the number of the block the Next gets next; the most bytes sent so far
        let (mut number, mut sent, mut most) = (0u8, 0u64, 0u64);
        let (mut asked, mut ended, mut polls) = (false, false, 1);
        let mut stop: Option<String> = None;
        loop {
            let t = self.w.token(REPLY_WAIT).await?;
            if stop.is_none() && p.cancelled() {
                stop = Some(CANCELLED.into());
            }
            match t {
                Token::Word(w @ (Word::Get | Word::Retry | Word::Restart)) => {
                    asked = true;
                    if stop.is_some() {
                        // refused, with a number that is never the expected one: a new
                        // .sync5 stops at once, an old one after six tries
                        let wants = if w == Word::Retry { number.wrapping_sub(1) } else { number };
                        self.w.send(b"Error", wants ^ 0x80).await?;
                        continue;
                    }
                    match w {
                        Word::Retry => {
                            let b = std::mem::take(&mut last);
                            self.w.send(&b, number.wrapping_sub(1)).await?;
                            last = b;
                        }
                        Word::Restart => {
                            if let Err(e) = file.rewind().await {
                                stop = Some(format!("{local}: {e}"));
                            }
                            (number, sent, ended) = (0, 0, false);
                            self.w.send(b"Back", 0).await?;
                        }
                        _ => {
                            let mut b = vec![0; self.block];
                            let mut n = 0;
                            while n < b.len() {
                                match file.read(&mut b[n..]).await {
                                    Ok(0) => break,
                                    Ok(k) => n += k,
                                    Err(e) => {
                                        stop = Some(format!("{local}: {e}"));
                                        break;
                                    }
                                }
                            }
                            if stop.is_some() {
                                self.w.send(b"Error", number ^ 0x80).await?;
                                continue;
                            }
                            b.truncate(n);
                            self.w.send(&b, number).await?;
                            ended = b.is_empty();
                            last = b;
                            number = number.wrapping_add(1);
                            sent += n as u64;
                            if sent > most {
                                let _ = p.add(sent - most); // a stop is seen at the next word
                                most = sent;
                            }
                        }
                    }
                }
                Token::Frame { payload, number } => {
                    self.w.send(b"Ok", number).await?;
                    if payload.first() == Some(&b'F') {
                        // versions before 5.9.17 leave the half file there
                        if asked && !self.ident.dot((5, 9, 17)) {
                            self.poll().await?;
                            self.ask(&[b"X", remote.as_bytes()].concat(), 1).await?;
                        }
                        return Err(Fail::Op(stop.unwrap_or_else(|| refusal(&payload, remote))));
                    }
                }
                Token::Word(Word::Poll) if !asked && polls > 0 => polls -= 1,
                Token::Word(Word::Poll) => {
                    self.polled = true;
                    return match stop {
                        Some(e) => Err(Fail::Op(e)),
                        None if ended => Ok(()),
                        None if !asked => Err(Fail::Op(unheard())),
                        None => Err(Fail::Op(tr(&format!("{remote}: a Next abbahagyta a fogadást"), &format!("{remote}: the Next stopped receiving")))),
                    };
                }
                Token::Word(Word::Bye) => {
                    let _ = self.w.send(b"Later", 0).await;
                    return Err(Fail::Link(lost()));
                }
                Token::Word(Word::Listen) | Token::Bad | Token::Junk => {}
            }
        }
    }

    /// Sends the Next back to BASIC, and waits until it has read that.
    async fn quit(&mut self) {
        if self.w.send(b"Q", 0).await.is_err() {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while let Ok(t) = self.w.read_token().await {
                if matches!(t, Token::Word(Word::Bye)) {
                    let _ = self.w.send(b"Later", 0).await;
                }
            }
        })
        .await;
    }
}

fn unheard() -> String {
    tr("A Next nem kapta meg a parancsot, próbáld újra.", "The Next did not get the command, try again.")
}

// ───────────────────────────── the server ─────────────────────────────

/// Sent to the UI when a Next arrives or leaves.
#[derive(Serialize, Clone)]
struct StateEvent {
    session: String,
    connected: bool,
    text: String,
}

struct Shared {
    app: Option<AppHandle>,
    session: String,
    heard: Arc<AtomicU64>,
    online: watch::Sender<bool>,
    cmds: tokio::sync::Mutex<mpsc::UnboundedReceiver<Cmd>>,
    quit: AtomicBool,
    quit_now: Notify,
}

impl Shared {
    fn state(&self, connected: bool, text: String) {
        self.online.send_replace(connected);
        if let Some(app) = &self.app {
            let _ = app.emit("next-state", StateEvent { session: self.session.clone(), connected, text });
        }
    }
}

/// A Next that has said `Listen` and waits for its answer.
struct Seat {
    s: TcpStream,
    ip: IpAddr,
}

async fn handshake(mut s: TcpStream, ip: IpAddr) -> Option<Seat> {
    let mut b = [0u8; 6];
    let n = tokio::time::timeout(Duration::from_secs(10), async {
        let mut n = 0;
        while n < b.len() {
            match s.read(&mut b[n..]).await {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
            if !b"Listen".starts_with(&b[..n]) {
                break;
            }
        }
        n
    })
    .await
    .ok()?;
    if &b[..n] == b"Listen" {
        return Some(Seat { s, ip });
    }
    // the old .sync (Sync3…) understands this much
    let _ = s.write_all(&frame(b"Error", 0)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    None
}

async fn serve(listener: TcpListener, sh: Arc<Shared>) {
    let (tx, mut seats) = mpsc::channel::<Seat>(4);
    let mut hands = tokio::task::JoinSet::new();
    // at most one: aborted with this task
    let mut link = tokio::task::JoinSet::new();
    let mut who: Option<IpAddr> = None;
    loop {
        tokio::select! {
            r = listener.accept() => match r {
                Ok((s, a)) if hands.len() < 8 => {
                    let tx = tx.clone();
                    hands.spawn(async move { if let Some(seat) = handshake(s, a.ip()).await { let _ = tx.send(seat).await; } });
                }
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            },
            Some(_) = hands.join_next() => {}
            Some(_) = link.join_next() => who = None,
            Some(mut seat) = seats.recv() => {
                if who.is_some_and(|ip| ip != seat.ip) {
                    hands.spawn(async move {
                        let _ = seat.s.write_all(&frame(b"Busy", 0)).await;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    });
                    continue;
                }
                // the same Next again: it was switched off, or its Wi-Fi dropped
                link.shutdown().await;
                who = Some(seat.ip);
                link.spawn(run_link(seat, sh.clone()));
            }
            _ = sh.quit_now.notified() => break,
        }
    }
    drop(listener);
    let _ = tokio::time::timeout(Duration::from_secs(4), link.join_next()).await;
}

async fn run_link(seat: Seat, sh: Arc<Shared>) {
    let mut l = Link { w: Wire::new(seat.s, sh.heard.clone()), ident: Ident::default(), block: SMALL_BLOCK, polled: false };
    let why = match link_loop(&mut l, &sh, seat.ip).await {
        Ok(()) => return, // sent home by us
        Err(Fail::Link(e) | Fail::Op(e)) => e,
    };
    sh.state(false, why);
}

async fn link_loop(l: &mut Link, sh: &Shared, ip: IpAddr) -> Result<(), Fail> {
    l.w.send(b"Listening", 0).await?;
    l.ask_ident().await?;
    let mut cmds = sh.cmds.lock().await;
    let name = if l.ident.kind == "sync" { format!(".sync5 {}", l.ident.version) } else { format!("{} {}", l.ident.kind, l.ident.version) };
    sh.state(true, format!("{ip} · {}", name.trim()).trim_end_matches([' ', '·']).to_string());
    let mut last = Instant::now();
    loop {
        l.poll().await?;
        if sh.quit.load(Ordering::Relaxed) {
            l.quit().await;
            return Ok(());
        }
        let cmd = if last.elapsed() < Duration::from_millis(1500) {
            tokio::select! {
                c = cmds.recv() => c,
                _ = tokio::time::sleep(HOLD) => None,
            }
        } else {
            cmds.try_recv().ok()
        };
        let Some(cmd) = cmd.filter(|c| c.state.compare_exchange(WAITING, TAKEN, Ordering::SeqCst, Ordering::SeqCst).is_ok()) else {
            l.w.send(b"I", 0).await?;
            continue;
        };
        let r = l.run(&cmd.op).await;
        last = Instant::now();
        match r {
            Ok(v) => drop(cmd.reply.send(Ok(v))),
            Err(Fail::Op(e)) => drop(cmd.reply.send(Err(e))),
            Err(Fail::Link(e)) => {
                let _ = cmd.reply.send(Err(e.clone()));
                return Err(Fail::Link(e));
            }
        }
    }
}

// ───────────────────────────── the connection ─────────────────────────────

pub struct Next {
    sh: Arc<Shared>,
    tx: mpsc::UnboundedSender<Cmd>,
    server: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for Next {
    fn drop(&mut self) {
        if let Some(h) = self.server.lock().unwrap().take() {
            h.abort();
        }
    }
}

/// Connections waiting for their Next, by site id.
fn waiting() -> &'static Mutex<HashMap<String, Arc<Notify>>> {
    static W: OnceLock<Mutex<HashMap<String, Arc<Notify>>>> = OnceLock::new();
    W.get_or_init(Default::default)
}

/// Stops waiting for the Next of this site.
pub fn cancel_wait(site: &str) {
    if let Some(n) = waiting().lock().unwrap().get(site) {
        n.notify_one();
    }
}

fn offline() -> String {
    tr("A Next nincs kapcsolódva. Írd be a Nexten: .sync5", "The Next is not connected. On the Next, type: .sync5")
}

impl Next {
    /// Opens the port and waits until a Next calls (or `cancel_wait`).
    pub async fn open(site: &Site, app: Option<AppHandle>, session: String) -> Result<(Self, String), String> {
        let port = if site.port == 0 { PORT } else { site.port };
        let me = Self::listen(port, app, session).await?.0;
        let stop = Arc::new(Notify::new());
        waiting().lock().unwrap().insert(site.id.clone(), stop.clone());
        let mut online = me.sh.online.subscribe();
        let ok = tokio::select! {
            r = online.wait_for(|on| *on) => r.is_ok(),
            _ = stop.notified() => false,
        };
        waiting().lock().unwrap().remove(&site.id);
        if !ok {
            me.close().await;
            return Err(CANCELLED.into());
        }
        Ok((me, "/".into()))
    }

    async fn listen(port: u16, app: Option<AppHandle>, session: String) -> Result<(Self, u16), String> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                tr(
                    &format!("A {port}-as port foglalt: egy másik fül vagy program (pl. a ZX-Next-Unite) már várja a Nextet."),
                    &format!("Port {port} is in use: another tab or program (such as ZX-Next-Unite) is already waiting for the Next."),
                )
            } else {
                format!("port {port}: {e}")
            }
        })?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let (tx, rx) = mpsc::unbounded_channel();
        let sh = Arc::new(Shared {
            app,
            session,
            heard: Arc::new(AtomicU64::new(now())),
            online: watch::Sender::new(false),
            cmds: tokio::sync::Mutex::new(rx),
            quit: AtomicBool::new(false),
            quit_now: Notify::new(),
        });
        let server = tokio::spawn(serve(listener, sh.clone()));
        Ok((Self { sh, tx, server: Mutex::new(Some(server)) }, port))
    }

    /// Queues a command and waits for its result.
    async fn call(&self, op: Op) -> Result<Vec<Entry>, String> {
        let p = match &op {
            Op::Get { p, .. } | Op::Put { p, .. } => Some(p.clone()),
            _ => None,
        };
        let online = || *self.sh.online.borrow();
        if !online() {
            return Err(offline());
        }
        let state = Arc::new(AtomicU8::new(WAITING));
        let (reply, mut result) = oneshot::channel();
        self.tx.send(Cmd { op, state: state.clone(), reply }).map_err(|_| "NOT_CONNECTED".to_string())?;
        loop {
            tokio::select! {
                r = &mut result => return r.unwrap_or_else(|_| Err(lost())),
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
            let why = if p.as_ref().is_some_and(|p| p.cancelled()) {
                CANCELLED.to_string()
            } else if !online() {
                offline()
            } else if now().saturating_sub(self.sh.heard.load(Ordering::Relaxed)) > SILENT.as_millis() as u64 {
                tr("A Next nem jelentkezik (kikapcsolták, vagy az NMI menüben van?).", "No sign of the Next (switched off, or in its NMI menu?).")
            } else {
                continue;
            };
            // only if the Next has not taken it yet: a running command ends by itself
            if state.compare_exchange(WAITING, DROPPED, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return Err(why);
            }
        }
    }

    async fn simple(&self, code: u8, paths: &[&str]) -> Result<(), String> {
        let what = paths[0].to_string();
        let arg = paths.iter().map(|p| path_of(p)).collect::<Result<Vec<_>, _>>()?.join("\0").into_bytes();
        if arg.len() > MAX_PATH {
            return Err(too_long(&what));
        }
        self.call(Op::Simple { code, arg, what }).await.map(|_| ())
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        self.call(Op::List(path_of(path)?)).await
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.simple(b'M', &[path]).await
    }

    pub async fn remove(&self, path: &str, dir: bool) -> Result<(), String> {
        if !dir {
            return self.simple(b'X', &[path]).await;
        }
        // only an empty folder can be removed
        let mut dirs = vec![path.to_string()];
        let mut stack = vec![path.to_string()];
        while let Some(d) = stack.pop() {
            for e in self.list(&d).await? {
                let p = join(&d, &e.name);
                if e.dir {
                    dirs.push(p.clone());
                    stack.push(p);
                } else {
                    self.simple(b'X', &[&p]).await?;
                }
            }
        }
        for d in dirs.iter().rev() {
            self.simple(b'R', &[d]).await?;
        }
        Ok(())
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        self.simple(b'V', &[from, to]).await
    }

    pub async fn download(&self, remote: &str, local: &str, p: Progress) -> Result<(), String> {
        p.check()?;
        self.call(Op::Get { remote: path_of(remote)?, local: local.into(), p }).await.map(|_| ())
    }

    pub async fn upload(&self, local: &str, remote: &str, p: Progress) -> Result<(), String> {
        p.check()?;
        self.call(Op::Put { local: local.into(), remote: path_of(remote)?, p }).await.map(|_| ())
    }

    /// The Next goes back to BASIC, and the port is free again.
    pub async fn close(&self) {
        self.sh.quit.store(true, Ordering::Relaxed);
        self.sh.quit_now.notify_one();
        let server = self.server.lock().unwrap().take();
        if let Some(h) = server {
            let _ = h.await;
        }
    }
}

fn too_long(path: &str) -> String {
    tr(&format!("Túl hosszú útvonal a Nextnek: {path}"), &format!("Path too long for the Next: {path}"))
}

fn path_of(path: &str) -> Result<String, String> {
    let p = if path.len() > 1 { path.trim_end_matches('/') } else { path };
    if p.len() > MAX_PATH {
        return Err(too_long(path));
    }
    if p.contains('\0') {
        return Err(format!("bad path: {path}"));
    }
    Ok(if p.is_empty() { "/".into() } else { p.into() })
}

/// This computer's IPv4 addresses on the local network; the one its traffic
/// leaves through comes first (the rest may be virtual adapters).
pub fn addresses() -> Vec<String> {
    let main = std::net::UdpSocket::bind("0.0.0.0:0").ok().and_then(|s| {
        s.connect("192.0.2.1:9").ok()?; // picks a route, sends nothing
        s.local_addr().ok()
    });
    let mut out: Vec<Ipv4Addr> = vec![];
    if let Some(IpAddr::V4(ip)) = main.map(|a| a.ip()) {
        out.push(ip);
    }
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if let IpAddr::V4(ip) = i.ip() {
            out.push(ip);
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|ip| !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() && seen.insert(*ip));
    out.iter().map(|ip| ip.to_string()).collect()
}

// ───────────────────────────── the program for the SD card ─────────────────────────────

/// `.sync5` 5.9.20 (see next/README.txt)
pub const DOT: &[u8] = include_bytes!("../next/sync5");

/// Puts the dot command on the Next's SD card: `root` is the card's root.
pub fn save_kit(root: &Path) -> Result<String, String> {
    // an existing folder keeps its name's case
    let dir = std::fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir() && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("dot")))
        .ok_or_else(|| {
            tr(
                &format!("{}: nincs benne „dot” mappa, ez nem a Next SD kártyájának a gyökere.", root.display()),
                &format!("{}: there is no \"dot\" folder in it, so this is not the root of the Next's SD card.", root.display()),
            )
        })?;
    let p = dir.join("sync5");
    std::fs::write(&p, DOT).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(p.display().to_string())
}

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// How the fake Next misbehaves.
    #[derive(Clone, Copy, Default)]
    struct Quirks {
        /// does not know `Y`, does not tell file sizes, leaves half files
        old: bool,
        /// every 5th block is received damaged
        noisy: bool,
        /// drops the first command it gets
        deaf_once: bool,
    }

    /// The Next's half: a port of the dot command's loops, files in a folder.
    struct Fake {
        s: TcpStream,
        root: PathBuf,
        q: Quirks,
        blocks: u32,
    }

    impl Fake {
        async fn dial(port: u16, root: PathBuf, q: Quirks) -> Self {
            let mut f = Self { s: TcpStream::connect(("127.0.0.1", port)).await.unwrap(), root, q, blocks: 0 };
            assert_eq!(f.xfer(b"Listen").await.unwrap().0, b"Listening");
            f
        }

        /// Sends a word, reads the framed answer.
        async fn xfer(&mut self, w: &[u8]) -> Option<(Vec<u8>, u8)> {
            self.s.write_all(w).await.ok()?;
            self.answer().await
        }

        async fn answer(&mut self) -> Option<(Vec<u8>, u8)> {
            let n = self.s.read_u16().await.ok()? as usize;
            let mut b = vec![0; n - 2];
            self.s.read_exact(&mut b).await.ok()?;
            let p = b[..n - 5].to_vec();
            assert_eq!(checksums(&p), (b[n - 5], b[n - 4]));
            Some((p, b[n - 3]))
        }

        /// 0 = accepted, 1 = gave up
        async fn block(&mut self, p: &[u8], no: &mut u8) -> bool {
            for _ in 0..12 {
                self.blocks += 1;
                let mut f = frame(p, *no);
                if self.q.noisy && self.blocks % 5 == 0 {
                    f[2] ^= 0x55;
                }
                let Some((a, _)) = self.xfer(&f).await else { return false };
                match a[0] {
                    b'O' => {
                        *no = no.wrapping_add(1);
                        return true;
                    }
                    b'A' if !self.q.old => return false,
                    _ => {}
                }
            }
            false
        }

        fn path(&self, p: &str) -> PathBuf {
            self.root.join(p.trim_start_matches('/'))
        }

        async fn status(&mut self, ok: bool) {
            self.block(if ok { b"O" } else { b"F" }, &mut 0).await;
        }

        async fn put(&mut self, path: &str) -> bool {
            let to = self.path(path);
            'restart: for _ in 0..6 {
                let Ok(mut f) = std::fs::File::create(&to) else { return false };
                let (mut no, mut fails) = (0u8, 0);
                let mut r = self.xfer(b"Get").await;
                loop {
                    let Some((d, n)) = r else { return false };
                    self.blocks += 1;
                    if n != no {
                        if d == b"Error" && n == no ^ 0x80 && !self.q.old {
                            drop(f);
                            let _ = std::fs::remove_file(&to);
                            return false;
                        }
                        self.xfer(b"Restart").await;
                        continue 'restart;
                    }
                    if self.q.noisy && self.blocks % 5 == 0 {
                        fails += 1;
                        assert!(fails < 6);
                        r = self.xfer(b"Retry").await;
                        continue;
                    }
                    fails = 0;
                    if d.is_empty() {
                        return true;
                    }
                    std::io::Write::write_all(&mut f, &d).unwrap();
                    no = no.wrapping_add(1);
                    r = self.xfer(b"Get").await;
                }
            }
            false
        }

        async fn get(&mut self, path: &str) {
            let mut no = 0;
            if let Ok(data) = std::fs::read(self.path(path)) {
                let size = if self.q.old { 0 } else { data.len() as u32 };
                let head = [b"N", size.to_le_bytes().as_slice(), &[path.len() as u8], path.as_bytes()].concat();
                let mut ok = self.block(&head, &mut no).await;
                for c in data.chunks(1024) {
                    ok = ok && self.block(&[b"D", c].concat(), &mut no).await;
                }
                if ok {
                    self.block(b"E", &mut no).await;
                }
            }
            self.block(b"B", &mut no).await;
        }

        async fn list(&mut self, path: &str) {
            let Ok(rd) = std::fs::read_dir(self.path(path)) else { return self.status(false).await };
            let (mut no, mut b) = (0, b"D\x01\0\0\0\0\x01.".to_vec());
            for e in rd.flatten() {
                let (m, n) = (e.metadata().unwrap(), e.file_name().into_string().unwrap());
                b.push(m.is_dir() as u8);
                b.extend((m.len() as u32).to_le_bytes());
                b.push(n.len() as u8);
                b.extend(n.bytes());
                if b.len() > 200 {
                    self.block(&b, &mut no).await;
                    b = b"D".to_vec();
                }
            }
            self.block(&b, &mut no).await;
            self.block(b"E", &mut no).await;
        }

        /// Until `Q` (true) or the end of the connection (false).
        async fn run(mut self) -> bool {
            loop {
                let Some((c, _)) = self.xfer(b"Poll").await else { return false };
                let arg = String::from_utf8(c[1..].to_vec()).unwrap();
                if c[0] != b'I' && c[0] != b'Y' && std::mem::take(&mut self.q.deaf_once) {
                    // its poll timed out: it polls again without an answer
                    self.s.write_all(b"Poll").await.unwrap();
                    continue;
                }
                match c[0] {
                    b'I' => tokio::time::sleep(Duration::from_millis(5)).await,
                    b'Q' => return true,
                    b'Y' if self.q.old => {}
                    b'Y' if arg == "block2" => {
                        self.block(b"O2", &mut 0).await;
                    }
                    b'Y' => {
                        self.block(b"Osync\x005.9.20", &mut 0).await;
                    }
                    b'L' => self.list(&arg).await,
                    b'G' => self.get(&arg).await,
                    b'P' => {
                        let path = arg.split('\0').next().unwrap().to_string();
                        if !self.put(&path).await {
                            self.status(false).await;
                        }
                    }
                    b'M' => { let r = std::fs::create_dir(self.path(&arg)).is_ok(); self.status(r).await }
                    b'R' => { let r = std::fs::remove_dir(self.path(&arg)).is_ok(); self.status(r).await }
                    b'X' => { let r = std::fs::remove_file(self.path(&arg)).is_ok(); self.status(r).await }
                    b'V' => { let (a, b) = arg.split_once('\0').map(|(a, b)| (self.path(a), self.path(b))).unwrap(); let r = std::fs::rename(a, b).is_ok(); self.status(r).await }
                    x => panic!("opcode {x}"),
                }
            }
        }
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("filestar-next-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("card")).unwrap();
        d
    }

    fn progress() -> (Progress, Arc<AtomicBool>) {
        let c = Arc::new(AtomicBool::new(false));
        (Progress::new(None, String::new(), 0, c.clone()), c)
    }

    async fn start(root: &Path, q: Quirks) -> (Next, u16, tokio::task::JoinHandle<bool>) {
        let (n, port) = Next::listen(0, None, String::new()).await.unwrap();
        let f = tokio::spawn(Fake::dial(port, root.join("card"), q).await.run());
        n.sh.online.subscribe().wait_for(|x| *x).await.unwrap();
        (n, port, f)
    }

    async fn round_trip(name: &str, q: Quirks) {
        let d = folder(name);
        let (n, _, fake) = start(&d, q).await;
        n.list("/").await.unwrap();
        // more than 256 blocks, so that the block number wraps; an exact multiple; empty
        for len in [300_001usize, 1024 * 4, 0, 1] {
            let data: Vec<u8> = (0..len).map(|i| (i * 7 + i / 251) as u8).collect();
            let (src, back) = (d.join("src"), d.join("back"));
            std::fs::write(&src, &data).unwrap();
            let (p, _) = progress();
            n.upload(src.to_str().unwrap(), "/a file.nex", p.clone()).await.unwrap();
            assert_eq!(p.done(), len as u64);
            assert_eq!(std::fs::read(d.join("card/a file.nex")).unwrap(), data);
            let (p, _) = progress();
            n.download("/a file.nex", back.to_str().unwrap(), p.clone()).await.unwrap();
            assert_eq!(p.done(), len as u64);
            assert_eq!(std::fs::read(&back).unwrap(), data);
        }
        n.mkdir("/games").await.unwrap();
        assert!(n.mkdir("/games").await.is_err());
        n.rename("/a file.nex", "/games/b.nex").await.unwrap();
        n.mkdir("/games/sub").await.unwrap();
        let l = n.list("/games/").await.unwrap();
        assert_eq!(l.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect::<Vec<_>>(), [("sub", true, 0), ("b.nex", false, 1)]);
        n.remove("/games", true).await.unwrap();
        assert!(n.list("/").await.unwrap().is_empty());
        assert!(n.list("/none").await.is_err());
        assert!(n.download("/none", d.join("none").to_str().unwrap(), progress().0).await.is_err());
        assert!(!d.join("none").exists());
        assert!(n.upload(d.join("src").to_str().unwrap(), "/no/such", progress().0).await.is_err());
        assert!(n.upload(d.join("not there").to_str().unwrap(), "/x", progress().0).await.is_err());
        assert!(n.list(&"/x".repeat(200)).await.is_err());
        n.list("/").await.unwrap(); // still in step
        n.close().await;
        assert!(fake.await.unwrap()); // sent back to BASIC
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn files_both_ways() {
        round_trip("new", Quirks::default()).await;
    }

    #[tokio::test]
    async fn old_version() {
        round_trip("old", Quirks { old: true, ..Default::default() }).await;
    }

    #[tokio::test]
    async fn damaged_blocks() {
        round_trip("noisy", Quirks { noisy: true, ..Default::default() }).await;
    }

    #[tokio::test]
    async fn unheard_command() {
        // the first command (a listing) is lost: it is sent again at the second poll
        round_trip("deaf", Quirks { deaf_once: true, ..Default::default() }).await;
    }

    #[tokio::test]
    async fn stop_a_transfer() {
        for old in [false, true] {
            let d = folder(if old { "stop-old" } else { "stop" });
            let (n, _, _f) = start(&d, Quirks { old, ..Default::default() }).await;
            let (big, back) = (d.join("big"), d.join("back"));
            std::fs::write(&big, vec![7u8; 8_000_000]).unwrap();
            for up in [true, false] {
                if !up {
                    std::fs::copy(&big, d.join("card/big")).unwrap();
                }
                let (p, stop) = progress();
                let watch = async {
                    while p.done() == 0 {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    stop.store(true, Ordering::Relaxed);
                };
                let go = async {
                    if up { n.upload(big.to_str().unwrap(), "/big", p.clone()).await } else { n.download("/big", back.to_str().unwrap(), p.clone()).await }
                };
                let (r, _) = tokio::join!(go, watch);
                assert_eq!(r.unwrap_err(), CANCELLED);
                assert!(p.done() < 8_000_000);
                // no half file on either side, and the next command works
                assert_eq!(n.list("/").await.unwrap().len(), if up { 0 } else { 1 });
                assert!(!back.exists());
            }
            n.close().await;
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[tokio::test]
    async fn comes_back() {
        let d = folder("back");
        let (n, port, f) = start(&d, Quirks::default()).await;
        n.list("/").await.unwrap();
        // the same Next again, while its old connection still looks alive
        let f2 = tokio::spawn(Fake::dial(port, d.join("card"), Quirks::default()).await.run());
        assert!(!f.await.unwrap());
        n.sh.online.subscribe().wait_for(|x| *x).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        n.list("/").await.unwrap();
        // it is switched off
        f2.abort();
        n.sh.online.subscribe().wait_for(|x| !*x).await.unwrap();
        assert!(n.list("/").await.unwrap_err().contains(".sync5"));
        let _f3 = tokio::spawn(Fake::dial(port, d.join("card"), Quirks::default()).await.run());
        n.sh.online.subscribe().wait_for(|x| *x).await.unwrap();
        n.list("/").await.unwrap();
        n.close().await;
        // the port is free again
        TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await.unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn waiting_can_be_stopped() {
        let probe = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let site = Site { id: "wait-test".into(), port: probe.local_addr().unwrap().port(), ..Default::default() };
        // the port is taken
        assert!(Next::open(&site, None, String::new()).await.is_err());
        drop(probe);
        let (r, _) = tokio::join!(Next::open(&site, None, String::new()), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel_wait("wait-test");
        });
        assert_eq!(r.err().unwrap(), CANCELLED);
        TcpListener::bind((Ipv4Addr::UNSPECIFIED, site.port)).await.unwrap();
    }

    #[test]
    fn names_stay_in_their_folder() {
        let mut out = vec![];
        for n in ["../x", "a\\b", "c:x", "..", "ok.nex"] {
            parse_entries(&[&[0, 1, 0, 0, 0, n.len() as u8], n.as_bytes()].concat(), &mut out);
        }
        assert_eq!(out.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["ok.nex"]);
        parse_entries(&[0, 1, 0, 0, 0, 200, b'x'], &mut out); // cut short
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn kit_goes_in_dot() {
        let d = folder("kit");
        assert!(save_kit(&d).is_err());
        std::fs::create_dir(d.join("DOT")).unwrap();
        save_kit(&d).unwrap();
        assert_eq!(std::fs::read(d.join("DOT/sync5")).unwrap(), DOT);
        let _ = std::fs::remove_dir_all(&d);
    }
}
