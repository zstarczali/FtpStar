//! The Commodore Ultimate family (Ultimate 64, Ultimate II+, II+L, C64
//! Ultimate): the files go over the device's own FTP server (see ftp.rs), and
//! running, mounting and resetting through its REST API (/v1/…, firmware 3.11+).
//! The network password, when one is set, goes in the X-Password header.

use crate::settings::Site;
use serde::Deserialize;
use serde_json::Value;

/// One REST call, from the UI.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Req {
    /// status | run_prg | load_prg | run_crt | sidplay | modplay | mount |
    /// drive_reset | drive_remove | drive_on | drive_off |
    /// reset | reboot | pause | resume | poweroff | menu_button
    pub op: String,
    /// A file on the Ultimate ("/USB0/games/x.prg").
    pub file: Option<String>,
    /// A file on this computer, sent in the request instead of `file`.
    pub local: Option<String>,
    /// Drive "a" or "b" for mount and the drive commands.
    pub drive: Option<String>,
    /// mount: readwrite | readonly | unlinked
    pub mode: Option<String>,
    /// sidplay: song number (1-based)
    pub song: Option<u32>,
}

fn base(site: &Site) -> Result<String, String> {
    let host = site.host.trim().trim_end_matches('/');
    let host = host.strip_prefix("http://").unwrap_or(host);
    if host.is_empty() {
        return Err(crate::settings::tr("Nincs megadva az Ultimate címe.", "The Ultimate's address is missing."));
    }
    Ok(format!("http://{host}"))
}

fn client() -> Result<reqwest::Client, String> {
    // uploads of a large image to a slow II+ need more than the browsing timeout
    reqwest::Client::builder()
        .connect_timeout(crate::settings::net_timeout())
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())
}

/// The device answers JSON with an "errors" array; a non-empty one is a failure.
async fn finish(r: reqwest::Response) -> Result<Value, String> {
    let status = r.status();
    if status == reqwest::StatusCode::FORBIDDEN {
        return Err(crate::settings::tr(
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

/// Runs one call; for `status` it returns {info, drives}.
pub async fn call(site: &Site, req: Req) -> Result<Value, String> {
    let base = base(site)?;
    let c = client()?;
    let auth = |b: reqwest::RequestBuilder| if site.password.is_empty() { b } else { b.header("X-Password", &site.password) };
    let get = |path: &str| auth(c.get(format!("{base}{path}")));

    if req.op == "status" {
        let info = finish(get("/v1/info").send().await.map_err(|e| format!("{base}: {e}"))?).await?;
        let drives = finish(get("/v1/drives").send().await.map_err(|e| e.to_string())?).await.unwrap_or(Value::Null);
        return Ok(serde_json::json!({ "info": info, "drives": drives.get("drives").cloned().unwrap_or(Value::Null) }));
    }

    let (path, mut query): (String, Vec<(&str, String)>) = match req.op.as_str() {
        "run_prg" | "load_prg" | "run_crt" | "sidplay" | "modplay" => (format!("/v1/runners:{}", req.op), vec![]),
        "mount" => (format!("/v1/drives/{}:mount", drive_of(&req)?), vec![]),
        "drive_reset" | "drive_remove" | "drive_on" | "drive_off" => (format!("/v1/drives/{}:{}", drive_of(&req)?, &req.op[6..]), vec![]),
        "reset" | "reboot" | "pause" | "resume" | "poweroff" | "menu_button" => (format!("/v1/machine:{}", req.op), vec![]),
        op => return Err(format!("unknown Ultimate command: {op}")),
    };
    let name = req.file.as_deref().or(req.local.as_deref()).unwrap_or("");
    if req.op == "mount" {
        if let Some(t) = disk_type(name) {
            query.push(("type", t.into()));
        }
        if let Some(m) = req.mode.as_deref().filter(|m| ["readwrite", "readonly", "unlinked"].contains(m)) {
            query.push(("mode", m.into()));
        }
    }
    if req.op == "sidplay" {
        if let Some(n) = req.song.filter(|&n| n > 0) {
            query.push(("songnr", n.to_string()));
        }
    }
    let url = format!("{base}{path}");

    let r = if let Some(local) = req.local.as_deref() {
        // a file of this computer: sent along as a multipart attachment
        let data = tokio::fs::read(local).await.map_err(|e| format!("{local}: {e}"))?;
        let fname = std::path::Path::new(local).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let part = reqwest::multipart::Part::bytes(data).file_name(fname).mime_str("application/octet-stream").map_err(|e| e.to_string())?;
        auth(c.post(&url)).query(&query).multipart(reqwest::multipart::Form::new().part("file", part)).send().await
    } else {
        if let Some(f) = req.file.as_deref() {
            query.push((if req.op == "mount" { "image" } else { "file" }, f.to_string()));
        } else if path.starts_with("/v1/runners") || req.op == "mount" {
            return Err("no file given".into());
        }
        auth(c.put(&url)).query(&query).send().await
    };
    finish(r.map_err(|e| format!("{base}: {e}"))?).await
}
