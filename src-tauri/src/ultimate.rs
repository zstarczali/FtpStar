//! The Commodore Ultimate family (Ultimate 64, Ultimate II+, II+L, C64
//! Ultimate): the files go over the device's own FTP server (see ftp.rs), and
//! running, mounting and resetting through its REST API (/v1/…, firmware 3.11+).
//! The network password, when one is set, goes in the X-Password header.

use crate::settings::Site;
use serde::Deserialize;
use serde_json::Value;
use std::time::{Duration, Instant};

/// One REST call, from the UI.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Req {
    /// status | run_prg | load_prg | run_crt | sidplay | modplay | mount | run_disk |
    /// drive_reset | drive_remove | drive_on | drive_off |
    /// reset | reboot | pause | resume | poweroff | menu_button
    pub op: String,
    /// A file on the Ultimate ("/USB0/games/x.prg").
    pub file: Option<String>,
    /// A file on this computer, sent in the request instead of `file`.
    pub local: Option<String>,
    /// Drive "a" or "b" for mount and the drive commands; run_disk picks one when empty.
    pub drive: Option<String>,
    /// mount: readwrite | readonly | unlinked
    pub mode: Option<String>,
    /// sidplay: song number (1-based)
    pub song: Option<u32>,
}

struct Api {
    base: String,
    password: String,
    c: reqwest::Client,
}

fn tr(hu: &str, en: &str) -> String {
    crate::settings::tr(hu, en)
}

/// The device answers JSON with an "errors" array; a non-empty one is a failure.
async fn finish(r: reqwest::Response) -> Result<Value, String> {
    let status = r.status();
    if status == reqwest::StatusCode::FORBIDDEN {
        return Err(tr(
            "Az Ultimate elutasította a kérést: hibás vagy hiányzó hálózati jelszó (az oldal Jelszó mezője).",
            "The Ultimate refused the request: wrong or missing network password (the site's Password field).",
        ));
    }
    let text = r.text().await.map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let errs: Vec<String> = v.get("errors").and_then(|e| e.as_array()).map(|a| a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect()).unwrap_or_default();
    if !errs.is_empty() {
        return Err(errs.join("; "));
    }
    if !status.is_success() {
        let t = text.trim();
        return Err(format!("HTTP {status}{}", if t.is_empty() { String::new() } else { format!(": {}", t.chars().take(200).collect::<String>()) }));
    }
    Ok(v)
}

impl Api {
    fn new(site: &Site) -> Result<Self, String> {
        let host = site.host.trim().trim_end_matches('/');
        let host = host.strip_prefix("http://").unwrap_or(host);
        if host.is_empty() {
            return Err(tr("Nincs megadva az Ultimate címe.", "The Ultimate's address is missing."));
        }
        // uploads of a large image to a slow II+ need more than the browsing timeout
        let c = reqwest::Client::builder().connect_timeout(crate::settings::net_timeout()).timeout(Duration::from_secs(120)).build().map_err(|e| e.to_string())?;
        Ok(Self { base: format!("http://{host}"), password: site.password.clone(), c })
    }

    fn req(&self, m: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let b = self.c.request(m, format!("{}{path}", self.base));
        if self.password.is_empty() { b } else { b.header("X-Password", &self.password) }
    }

    async fn send(&self, b: reqwest::RequestBuilder) -> Result<Value, String> {
        finish(b.send().await.map_err(|e| format!("{}: {e}", self.base))?).await
    }

    async fn get(&self, path: &str) -> Result<Value, String> {
        self.send(self.req(reqwest::Method::GET, path)).await
    }

    async fn put(&self, path: &str, query: &[(&str, String)]) -> Result<Value, String> {
        self.send(self.req(reqwest::Method::PUT, path).query(query)).await
    }

    /// A file of this computer, sent along as a multipart attachment.
    async fn post_file(&self, path: &str, query: &[(&str, String)], local: &str) -> Result<Value, String> {
        let data = tokio::fs::read(local).await.map_err(|e| format!("{local}: {e}"))?;
        let fname = std::path::Path::new(local).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let part = reqwest::multipart::Part::bytes(data).file_name(fname).mime_str("application/octet-stream").map_err(|e| e.to_string())?;
        self.send(self.req(reqwest::Method::POST, path).query(query).multipart(reqwest::multipart::Form::new().part("file", part))).await
    }

    /// The file on the Ultimate (PUT with `key`=path) or a local one (POST).
    async fn with_file(&self, path: &str, mut query: Vec<(&str, String)>, key: &'static str, req: &Req) -> Result<Value, String> {
        if let Some(local) = req.local.as_deref() {
            return self.post_file(path, &query, local).await;
        }
        let f = req.file.as_deref().ok_or("no file given")?;
        query.push((key, f.to_string()));
        self.put(path, &query).await
    }

    async fn readmem(&self, addr: u16, len: usize) -> Result<Vec<u8>, String> {
        let r = self.req(reqwest::Method::GET, "/v1/machine:readmem").query(&[("address", format!("{addr:04X}")), ("length", len.to_string())]).send().await.map_err(|e| format!("{}: {e}", self.base))?;
        if !r.status().is_success() {
            return finish(r).await.map(|_| vec![]);
        }
        Ok(r.bytes().await.map_err(|e| e.to_string())?.to_vec())
    }

    async fn writemem(&self, addr: u16, data: &[u8]) -> Result<(), String> {
        let hex: String = data.iter().map(|b| format!("{b:02X}")).collect();
        self.put("/v1/machine:writemem", &[("address", format!("{addr:04X}")), ("data", hex)]).await.map(|_| ())
    }

    /// Drive "a" / "b" as the device reports it.
    async fn drive(&self, id: &str) -> Result<Value, String> {
        let v = self.get("/v1/drives").await?;
        Ok(v["drives"].as_array().and_then(|a| a.iter().find_map(|d| d.get(id).cloned())).unwrap_or(Value::Null))
    }
}

fn drive_of(req: &Req) -> Result<String, String> {
    let d = req.drive.as_deref().unwrap_or("a").trim().to_ascii_lowercase();
    if d == "a" || d == "b" {
        Ok(d)
    } else {
        Err(format!("unknown drive: {d}"))
    }
}

fn disk_type(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "d64" => "d64",
        "g64" => "g64",
        "d71" => "d71",
        "g71" => "g71",
        "d81" => "d81",
        _ => return None,
    })
}

/// The drive model an image needs.
fn drive_model(t: &str) -> &'static str {
    match t {
        "d71" | "g71" => "1571",
        "d81" => "1581",
        _ => "1541",
    }
}

/// "READY." in screen codes.
const READY: [u8; 6] = [0x12, 0x05, 0x01, 0x04, 0x19, 0x2E];

fn readies(screen: &[u8]) -> usize {
    screen.windows(READY.len()).filter(|w| *w == READY).count()
}

/// Waits until the screen at $0400 shows at least `n` "READY." and the
/// keyboard buffer is empty; false on timeout.
async fn wait_ready(api: &Api, n: usize, limit: Duration) -> Result<bool, String> {
    let start = Instant::now();
    while start.elapsed() < limit {
        tokio::time::sleep(Duration::from_millis(600)).await;
        let screen = api.readmem(0x0400, 1000).await?;
        if readies(&screen) >= n && api.readmem(0x00C6, 1).await?.first() == Some(&0) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Types into the keyboard buffer ($0277, at most 10 characters; $C6 = count).
async fn type_keys(api: &Api, keys: &[u8]) -> Result<(), String> {
    api.writemem(0x0277, &keys[..keys.len().min(10)]).await?;
    api.writemem(0x00C6, &[keys.len().min(10) as u8]).await
}

/// Mounts a disk image, resets the C64 and types LOAD"*",<dev>,1 then RUN, as
/// one would by hand. The drive: the one asked for, else the one on device 8
/// (switched on and to the image's model when needed). Returns {drive, bus, run, dma?}:
/// run = false when no READY came after the load (the program started by itself
/// or is still loading), so RUN was not typed.
async fn run_disk(api: &Api, site: &Site, req: &Req) -> Result<Value, String> {
    let name = req.file.as_deref().or(req.local.as_deref()).unwrap_or("");
    let t = disk_type(name).ok_or_else(|| tr("Ez nem lemezkép (.d64, .g64, .d71, .g71, .d81).", "Not a disk image (.d64, .g64, .d71, .g71, .d81)."))?;
    let model = drive_model(t);
    let drives = api.get("/v1/drives").await?;
    let find = |id: &str| drives["drives"].as_array().and_then(|a| a.iter().find_map(|d| d.get(id).cloned())).unwrap_or(Value::Null);
    let id = match req.drive.as_deref() {
        Some(_) => drive_of(req)?,
        // device 8, as the rest of a multi-part program is loaded from there
        None => ["a", "b"].into_iter().find(|id| find(id)["bus_id"].as_u64() == Some(8)).unwrap_or("a").to_string(),
    };
    let d = find(&id);
    if d["enabled"].as_bool() != Some(true) {
        api.put(&format!("/v1/drives/{id}:on"), &[]).await?;
    }
    if d["type"].as_str().is_some_and(|x| x != model) {
        api.put(&format!("/v1/drives/{id}:set_mode"), &[("mode", model.to_string())]).await?;
    }
    api.with_file(&format!("/v1/drives/{id}:mount"), vec![("type", t.to_string())], "image", req).await?;
    let bus = api.drive(&id).await?["bus_id"].as_u64().unwrap_or(if id == "a" { 8 } else { 9 });

    // a mark in $02A7 (unused, zeroed by the KERNAL's RAMTAS at a cold start):
    // the old screen's READY. does not count until the reset has really happened
    api.writemem(0x02A7, &[0xA5]).await?;
    api.put("/v1/machine:reset", &[]).await?;
    // a reading DMA while the machine is still in reset is not welcome: a short pause first
    tokio::time::sleep(Duration::from_millis(500)).await;
    let start = Instant::now();
    while api.readmem(0x02A7, 1).await?.first() == Some(&0xA5) {
        if start.elapsed() > Duration::from_secs(5) {
            return Err(tr("A C64 nem indult újra.", "The C64 did not restart."));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    if !wait_ready(api, 1, Duration::from_secs(6)).await? {
        // no READY: a cartridge (Retro Replay, Final…) has its menu up, or a
        // fastloader. Then the disk's first PRG goes in by DMA, as the
        // Ultimate's own "Run" does; the disk stays mounted for what it loads next.
        let name = first_prg(site, req).await?;
        return Ok(serde_json::json!({ "drive": id, "bus": bus, "run": true, "dma": name }));
    }
    // lO"*",8,1⏎ — "L" + shifted "O" is LOAD's abbreviation, so it fits the 10 key buffer
    let mut keys = vec![b'L', 0xCF, b'"', b'*', b'"', b','];
    keys.extend(bus.to_string().bytes());
    if bus < 10 {
        keys.extend(b",1");
    }
    keys.push(13);
    type_keys(api, &keys).await?;
    // the second READY. comes when the load has finished
    let run = wait_ready(api, 2, Duration::from_secs(240)).await?;
    if run {
        type_keys(api, b"RUN\r").await?;
    }
    Ok(serde_json::json!({ "drive": id, "bus": bus, "run": run }))
}

/// The image's bytes: the local file, or a copy fetched over the Ultimate's FTP.
async fn image_bytes(site: &Site, req: &Req) -> Result<Vec<u8>, String> {
    if let Some(local) = req.local.as_deref() {
        return tokio::fs::read(local).await.map_err(|e| format!("{local}: {e}"));
    }
    let remote = req.file.as_deref().ok_or("no file given")?;
    let tmp = std::env::temp_dir().join(format!("filestar-ultimate-{}.img", std::process::id()));
    let tmp_s = tmp.to_string_lossy().into_owned();
    let (ftp, _) = crate::ftp::Ftp::open(site.clone(), site.password.clone()).await?;
    let p = crate::xfer::Progress::new(None, "ultimate".into(), 0, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let r = ftp.download(remote, &tmp_s, p).await;
    ftp.close().await;
    r?;
    let data = tokio::fs::read(&tmp).await.map_err(|e| e.to_string());
    let _ = tokio::fs::remove_file(&tmp).await;
    data
}

/// Runs the first PRG of the image with run_prg (DMA load + RUN); its name.
async fn first_prg(site: &Site, req: &Req) -> Result<String, String> {
    let api = Api::new(site)?;
    let name = req.file.as_deref().or(req.local.as_deref()).unwrap_or("");
    let kind = name.rsplit_once('.').and_then(|(_, e)| crate::cbm::Kind::parse(e)).ok_or_else(|| {
        tr(
            "Reset után nem jött READY (cartridge vagy gyorstöltő van bekapcsolva?), és G64/G71 képből nem tudom kivenni az első programot. Kapcsold ki a cartridge-et az Ultimate menüjében.",
            "No READY after the reset (a cartridge or fastloader enabled?), and the first program cannot be taken from a G64/G71 image. Switch the cartridge off in the Ultimate's menu.",
        )
    })?;
    let img = crate::cbm::Image::from_bytes(image_bytes(site, req).await?, Some(kind))?;
    let first = img.list()?.into_iter().find(|e| e.perms.as_deref().is_some_and(|t| t.trim_start_matches('*').starts_with("PRG"))).ok_or_else(|| tr("A lemezen nincs PRG fájl.", "There is no PRG file on the disk."))?;
    let data = img.read_file(&first.name)?;
    let part = reqwest::multipart::Part::bytes(data).file_name(first.name.clone()).mime_str("application/octet-stream").map_err(|e| e.to_string())?;
    api.send(api.req(reqwest::Method::POST, "/v1/runners:run_prg").multipart(reqwest::multipart::Form::new().part("file", part))).await?;
    Ok(first.name)
}

/// Runs one call; for `status` it returns {info, drives}.
pub async fn call(site: &Site, req: Req) -> Result<Value, String> {
    let api = Api::new(site)?;
    match req.op.as_str() {
        "status" => {
            let info = api.get("/v1/info").await?;
            let drives = api.get("/v1/drives").await.unwrap_or(Value::Null);
            Ok(serde_json::json!({ "info": info, "drives": drives.get("drives").cloned().unwrap_or(Value::Null) }))
        }
        "run_disk" => run_disk(&api, site, &req).await,
        "run_prg" | "load_prg" | "run_crt" | "modplay" => api.with_file(&format!("/v1/runners:{}", req.op), vec![], "file", &req).await,
        "sidplay" => {
            let q = req.song.filter(|&n| n > 0).map(|n| vec![("songnr", n.to_string())]).unwrap_or_default();
            api.with_file("/v1/runners:sidplay", q, "file", &req).await
        }
        "mount" => {
            let mut q = vec![];
            if let Some(t) = disk_type(req.file.as_deref().or(req.local.as_deref()).unwrap_or("")) {
                q.push(("type", t.to_string()));
            }
            if let Some(m) = req.mode.as_deref().filter(|m| ["readwrite", "readonly", "unlinked"].contains(m)) {
                q.push(("mode", m.to_string()));
            }
            api.with_file(&format!("/v1/drives/{}:mount", drive_of(&req)?), q, "image", &req).await
        }
        "drive_reset" | "drive_remove" | "drive_on" | "drive_off" => api.put(&format!("/v1/drives/{}:{}", drive_of(&req)?, &req.op[6..]), &[]).await,
        "reset" | "reboot" | "pause" | "resume" | "poweroff" | "menu_button" => api.put(&format!("/v1/machine:{}", req.op), &[]).await,
        op => Err(format!("unknown Ultimate command: {op}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_ready() {
        let mut s = vec![0x20u8; 1000];
        s[40..46].copy_from_slice(&READY);
        assert_eq!(readies(&s), 1);
        s[200..206].copy_from_slice(&READY);
        assert_eq!(readies(&s), 2);
    }

    #[test]
    fn models() {
        assert_eq!(drive_model(disk_type("X.D81").unwrap()), "1581");
        assert_eq!(drive_model(disk_type("a.g64").unwrap()), "1541");
        assert_eq!(drive_model(disk_type("a.d71").unwrap()), "1571");
        assert!(disk_type("a.prg").is_none());
    }
}
