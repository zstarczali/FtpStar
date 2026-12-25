//! Google Drive ("My Drive") through the Drive v3 API.
//!
//! Sign-in is the OAuth loopback flow for installed apps, with PKCE: FileStar
//! opens Google's sign-in page in the browser, which hands the code back to a
//! one-shot listener on 127.0.0.1. It needs the user's own OAuth client of type
//! "Desktop app" (client id and secret), saved with the site with the refresh
//! token it receives.
//!
//! Drive addresses files by id and lets a folder hold several items of one
//! name; FileStar shows paths, finds ids by listing each folder on the way (and
//! remembers them), and takes the first item of a name. Google Docs, Sheets,
//! Slides and Drawings have no file content: they are listed with the
//! extension they are exported to (.docx, .xlsx, .pptx, .png) and downloaded as
//! such.

use crate::xfer::{cancel_aware, join, sort_entries, split, Entry, Progress};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, Notify};

const AUTH: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
const SCOPE: &str = "https://www.googleapis.com/auth/drive";
const FOLDER: &str = "application/vnd.google-apps.folder";
/// Resumable-upload piece: a multiple of 256 KiB, as Drive requires (8 MiB).
const CHUNK: usize = 256 * 1024 * 32;
/// How long the browser sign-in may take.
const SIGN_IN_WAIT: Duration = Duration::from_secs(300);

/// Google's own formats → (extension shown, export MIME type).
const EXPORTS: &[(&str, &str, &str)] = &[
    ("application/vnd.google-apps.document", "docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
    ("application/vnd.google-apps.spreadsheet", "xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
    ("application/vnd.google-apps.presentation", "pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
    ("application/vnd.google-apps.drawing", "png", "image/png"),
];

fn export_of(mime: &str) -> Option<(&'static str, &'static str)> {
    EXPORTS.iter().find(|(m, _, _)| *m == mime).map(|(_, ext, to)| (*ext, *to))
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(crate::settings::net_timeout())
        .read_timeout(crate::settings::net_timeout().max(Duration::from_secs(30)))
        .user_agent(concat!("FileStar/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_default()
}

fn api_error(v: &Value, status: reqwest::StatusCode) -> String {
    v["error"]["message"]
        .as_str()
        .or(v["error_description"].as_str())
        .or(v["error"].as_str())
        .map(|m| format!("Google Drive: {m}"))
        .unwrap_or_else(|| format!("Google Drive: HTTP {status}"))
}

async fn json_of(r: reqwest::Response) -> Result<Value, String> {
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(v)
    } else {
        Err(api_error(&v, status))
    }
}

// ───────────────────────────── sign-in ─────────────────────────────

fn random_token() -> Result<String, String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

fn cancel_signal() -> &'static Notify {
    static N: OnceLock<Notify> = OnceLock::new();
    N.get_or_init(Notify::new)
}

/// Stops a sign-in that is waiting for the browser.
pub fn sign_in_cancel() {
    cancel_signal().notify_waiters();
}

#[derive(Serialize)]
pub struct SignIn {
    pub refresh_token: String,
    pub account: String,
}

/// The query parameters of the request line "GET /?a=1&b=2 HTTP/1.1".
fn query_of(request: &str) -> HashMap<String, String> {
    let target = request.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or_default();
    let q = target.split_once('?').map(|(_, q)| q).unwrap_or_default();
    q.split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), urlencoding::decode(&v.replace('+', " ")).map(|s| s.into_owned()).unwrap_or_default()))
        .collect()
}

async fn reply(sock: &mut tokio::net::TcpStream, status: &str, text: &str) {
    let body = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>FileStar</title></head>\
         <body style=\"font:16px system-ui,sans-serif;margin:3em;text-align:center\"><h2>FileStar</h2><p>{text}</p></body></html>"
    );
    let msg = format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = sock.write_all(msg.as_bytes()).await;
    let _ = sock.shutdown().await;
}

/// Opens Google's sign-in page and waits for the browser to come back.
pub async fn sign_in(client_id: &str, client_secret: &str, open: impl FnOnce(&str) -> Result<(), String>) -> Result<SignIn, String> {
    let (client_id, client_secret) = (client_id.trim(), client_secret.trim());
    if client_id.is_empty() || client_secret.is_empty() {
        return Err("GDRIVE_NO_CLIENT".into());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr().map_err(|e| e.to_string())?.port());
    let verifier = random_token()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token()?;
    let url = format!(
        "{AUTH}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={challenge}&code_challenge_method=S256&state={state}&access_type=offline&prompt=consent",
        urlencoding::encode(client_id),
        urlencoding::encode(&redirect),
        urlencoding::encode(SCOPE),
    );
    let cancelled = cancel_signal().notified();
    tokio::pin!(cancelled);
    open(&url)?;

    let deadline = tokio::time::sleep(SIGN_IN_WAIT);
    tokio::pin!(deadline);
    let code = loop {
        let (mut sock, _) = tokio::select! {
            r = listener.accept() => r.map_err(|e| e.to_string())?,
            _ = &mut cancelled => return Err("CANCELLED".into()),
            _ = &mut deadline => return Err("Google Drive: the sign-in timed out".into()),
        };
        let mut buf = vec![0u8; 8192];
        let n = tokio::time::timeout(Duration::from_secs(10), sock.read(&mut buf)).await.ok().and_then(|r| r.ok()).unwrap_or(0);
        let q = query_of(&String::from_utf8_lossy(&buf[..n]));
        if q.get("state").map(String::as_str) != Some(state.as_str()) {
            // the browser's favicon request, or a stray visitor
            reply(&mut sock, "404 Not Found", "").await;
            continue;
        }
        if let Some(e) = q.get("error") {
            reply(&mut sock, "200 OK", "The sign-in was not completed. You can close this tab.").await;
            return Err(format!("Google Drive: {e}"));
        }
        match q.get("code") {
            Some(c) => {
                reply(&mut sock, "200 OK", "Signed in. You can close this tab and return to FileStar.").await;
                break c.clone();
            }
            None => reply(&mut sock, "400 Bad Request", "").await,
        }
    };

    let http = client();
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("redirect_uri", redirect.as_str()),
        ("code_verifier", verifier.as_str()),
    ];
    let v = json_of(http.post(TOKEN).form(&form).send().await.map_err(|e| e.to_string())?).await?;
    let refresh = v["refresh_token"].as_str().unwrap_or_default().to_string();
    if refresh.is_empty() {
        return Err("Google Drive: no refresh token was granted".into());
    }
    let access = v["access_token"].as_str().unwrap_or_default();
    let about = http.get(format!("{API}/about?fields=user(emailAddress,displayName)")).bearer_auth(access).send().await.map_err(|e| e.to_string())?;
    let about = json_of(about).await.unwrap_or(Value::Null);
    let account = about["user"]["emailAddress"].as_str().or(about["user"]["displayName"].as_str()).unwrap_or("Google Drive");
    Ok(SignIn { refresh_token: refresh, account: account.into() })
}

// ───────────────────────────── the drive ─────────────────────────────

struct Token {
    access: String,
    expires: Instant,
}

#[derive(Clone)]
struct Item {
    id: String,
    mime: String,
}

pub struct GDrive {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    refresh: String,
    token: Mutex<Token>,
    /// "/a/b" → its id, filled by listing
    ids: std::sync::Mutex<HashMap<String, Item>>,
}

fn norm(path: &str) -> String {
    let p = path.trim_matches('/');
    if p.is_empty() {
        "/".into()
    } else {
        format!("/{p}")
    }
}

/// A name inside a Drive query string.
fn quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

impl GDrive {
    pub async fn open(client_id: &str, client_secret: &str, refresh: &str) -> Result<Self, String> {
        if refresh.is_empty() {
            return Err("GDRIVE_SIGN_IN".into());
        }
        let me = Self {
            http: client(),
            client_id: client_id.trim().into(),
            client_secret: client_secret.trim().into(),
            refresh: refresh.into(),
            token: Mutex::new(Token { access: String::new(), expires: Instant::now() }),
            ids: std::sync::Mutex::new(HashMap::from([("/".to_string(), Item { id: "root".into(), mime: FOLDER.into() })])),
        };
        me.access().await?;
        Ok(me)
    }

    async fn access(&self) -> Result<String, String> {
        let mut t = self.token.lock().await;
        if !t.access.is_empty() && t.expires > Instant::now() + Duration::from_secs(60) {
            return Ok(t.access.clone());
        }
        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
            ("refresh_token", self.refresh.as_str()),
        ];
        let r = self.http.post(TOKEN).form(&form).send().await.map_err(|e| e.to_string())?;
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(format!("GDRIVE_SIGN_IN:{}", api_error(&v, status)));
        }
        t.access = v["access_token"].as_str().unwrap_or_default().into();
        t.expires = Instant::now() + Duration::from_secs(v["expires_in"].as_u64().unwrap_or(3600));
        Ok(t.access.clone())
    }

    async fn send(&self, rb: reqwest::RequestBuilder) -> Result<Value, String> {
        json_of(rb.bearer_auth(self.access().await?).send().await.map_err(|e| e.to_string())?).await
    }

    fn cached(&self, path: &str) -> Option<Item> {
        self.ids.lock().unwrap().get(&norm(path)).cloned()
    }

    /// Forgets a path and everything under it.
    fn forget(&self, path: &str) {
        let p = norm(path);
        let under = format!("{p}/");
        self.ids.lock().unwrap().retain(|k, _| k != &p && !k.starts_with(&under));
    }

    /// The id of a path, listing the folders on the way when they are not known yet.
    async fn item(&self, path: &str) -> Result<Item, String> {
        let p = norm(path);
        if let Some(it) = self.cached(&p) {
            return Ok(it);
        }
        let (parent, _) = split(&p);
        Box::pin(self.list(&parent)).await?;
        self.cached(&p).ok_or_else(|| format!("Google Drive: {p}: not found"))
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        let dir = norm(path);
        let parent = Box::pin(self.item(&dir)).await?;
        if parent.mime != FOLDER {
            return Err(format!("Google Drive: {dir} is not a folder"));
        }
        let q = format!("'{}' in parents and trashed = false", quote(&parent.id));
        let mut page = String::new();
        let mut out = vec![];
        let mut found: Vec<(String, Item)> = vec![];
        loop {
            let mut req = self.http.get(format!("{API}/files")).query(&[
                ("q", q.as_str()),
                ("pageSize", "1000"),
                ("fields", "nextPageToken,files(id,name,mimeType,size,modifiedTime)"),
                ("orderBy", "folder,name"),
            ]);
            if !page.is_empty() {
                req = req.query(&[("pageToken", page.as_str())]);
            }
            let v = self.send(req).await?;
            for f in v["files"].as_array().cloned().unwrap_or_default() {
                let mime = f["mimeType"].as_str().unwrap_or_default().to_string();
                let mut name = f["name"].as_str().unwrap_or_default().replace('/', "_");
                let dir = mime == FOLDER;
                if !dir && mime.starts_with("application/vnd.google-apps.") {
                    match export_of(&mime) {
                        Some((ext, _)) => name = format!("{name}.{ext}"),
                        None => continue, // forms, sites, shortcuts: nothing to download
                    }
                }
                // Drive allows two items of one name; the first one wins
                if name.is_empty() || found.iter().any(|(n, _)| *n == name) {
                    continue;
                }
                let mtime = f["modifiedTime"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp());
                let size = f["size"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
                found.push((name.clone(), Item { id: f["id"].as_str().unwrap_or_default().into(), mime }));
                out.push(Entry { name, dir, size: if dir { 0 } else { size }, mtime, perms: None, link: false });
            }
            match v["nextPageToken"].as_str() {
                Some(t) => page = t.into(),
                None => break,
            }
        }
        {
            let mut ids = self.ids.lock().unwrap();
            let under = if dir == "/" { "/".to_string() } else { format!("{dir}/") };
            // drop the stale direct children, keep deeper folders known
            ids.retain(|k, _| !(k.starts_with(&under) && k.len() > under.len() && !k[under.len()..].contains('/')));
            for (name, it) in found {
                ids.insert(join(&dir, &name), it);
            }
        }
        sort_entries(&mut out);
        Ok(out)
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        let (parent, name) = split(&norm(path));
        let pid = self.item(&parent).await?.id;
        let v = self.send(self.http.post(format!("{API}/files?fields=id")).json(&json!({ "name": name, "mimeType": FOLDER, "parents": [pid] }))).await?;
        let id = v["id"].as_str().unwrap_or_default().to_string();
        self.ids.lock().unwrap().insert(norm(path), Item { id, mime: FOLDER.into() });
        Ok(())
    }

    /// Moves a file or a whole folder to the bin (Drive keeps it for 30 days).
    pub async fn remove(&self, path: &str) -> Result<(), String> {
        let it = self.item(path).await?;
        self.send(self.http.patch(format!("{API}/files/{}?fields=id", it.id)).json(&json!({ "trashed": true }))).await?;
        self.forget(path);
        Ok(())
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let it = self.item(from).await?;
        let (old_parent, _) = split(&norm(from));
        let (new_parent, mut name) = split(&norm(to));
        // a Google Doc keeps its name without the extension it is shown with
        if let Some((ext, _)) = export_of(&it.mime) {
            if let Some(stem) = name.strip_suffix(&format!(".{ext}")) {
                name = stem.to_string();
            }
        }
        let mut url = format!("{API}/files/{}?fields=id", it.id);
        if old_parent != new_parent {
            let (a, b) = (self.item(&new_parent).await?.id, self.item(&old_parent).await?.id);
            url.push_str(&format!("&addParents={a}&removeParents={b}"));
        }
        self.send(self.http.patch(url).json(&json!({ "name": name }))).await?;
        self.forget(from);
        self.forget(to);
        Ok(())
    }

    pub async fn download(&self, remote: &str, local: &str, p: Progress) -> Result<(), String> {
        let it = self.item(remote).await?;
        let url = match export_of(&it.mime) {
            Some((_, to)) => format!("{API}/files/{}/export?mimeType={}", it.id, urlencoding::encode(to)),
            None => format!("{API}/files/{}?alt=media", it.id),
        };
        let r = self.http.get(url).bearer_auth(self.access().await?).send().await.map_err(|e| cancel_aware(&p, e))?;
        if !r.status().is_success() {
            return json_of(r).await.map(|_| ());
        }
        if let Some(len) = r.content_length() {
            p.set_total(len);
        }
        let mut file = tokio::io::BufWriter::with_capacity(256 * 1024, tokio::fs::File::create(local).await.map_err(|e| format!("{local}: {e}"))?);
        let mut stream = r.bytes_stream();
        let res: Result<(), String> = async {
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| cancel_aware(&p, e))?;
                file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                p.add(chunk.len() as u64)?;
            }
            file.flush().await.map_err(|e| e.to_string())
        }
        .await;
        if res.is_err() {
            drop(file);
            let _ = tokio::fs::remove_file(local).await;
        }
        res
    }

    /// A resumable upload: a new file, or new content for the file of that name.
    pub async fn upload(&self, local: &str, remote: &str, p: Progress) -> Result<(), String> {
        let mut file = tokio::fs::File::open(local).await.map_err(|e| format!("{local}: {e}"))?;
        let total = file.metadata().await.map_err(|e| e.to_string())?.len();
        let remote = norm(remote);
        let (parent, name) = split(&remote);
        let existing = match self.item(&remote).await {
            Ok(it) if it.mime != FOLDER && !it.mime.starts_with("application/vnd.google-apps.") => Some(it.id),
            _ => None,
        };
        let start = match &existing {
            Some(id) => self.http.patch(format!("{UPLOAD}/{id}?uploadType=resumable&fields=id")).json(&json!({})),
            None => {
                let pid = self.item(&parent).await?.id;
                self.http.post(format!("{UPLOAD}?uploadType=resumable&fields=id")).json(&json!({ "name": name, "parents": [pid] }))
            }
        };
        let r = start.header("X-Upload-Content-Length", total).bearer_auth(self.access().await?).send().await.map_err(|e| e.to_string())?;
        if !r.status().is_success() {
            return json_of(r).await.map(|_| ());
        }
        let session = r.headers().get("location").and_then(|v| v.to_str().ok()).ok_or("Google Drive: no upload URL")?.to_string();

        let mut buf = vec![0u8; CHUNK];
        let mut sent: u64 = 0;
        let res: Result<Value, String> = async {
            loop {
                p.check()?;
                let mut n = 0;
                while n < CHUNK {
                    let k = file.read(&mut buf[n..]).await.map_err(|e| e.to_string())?;
                    if k == 0 {
                        break;
                    }
                    n += k;
                }
                let range = if n == 0 { format!("bytes */{total}") } else { format!("bytes {sent}-{}/{total}", sent + n as u64 - 1) };
                let r = self.http.put(&session).header("Content-Range", range).body(buf[..n].to_vec()).send().await.map_err(|e| cancel_aware(&p, e))?;
                let status = r.status();
                sent += n as u64;
                if n > 0 {
                    p.add(n as u64)?;
                }
                if status.as_u16() == 308 {
                    if n == 0 {
                        return Err("Google Drive: the upload did not finish".into());
                    }
                    continue;
                }
                return json_of(r).await;
            }
        }
        .await;
        match res {
            Ok(v) => {
                if let Some(id) = v["id"].as_str() {
                    self.ids.lock().unwrap().insert(remote, Item { id: id.into(), mime: String::new() });
                }
                Ok(())
            }
            Err(e) => {
                let _ = self.http.delete(&session).send().await; // end the session
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_redirect_query() {
        let q = query_of("GET /?state=abc&code=4%2F0Ab-x&scope=a+b HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(q["state"], "abc");
        assert_eq!(q["code"], "4/0Ab-x");
        assert_eq!(q["scope"], "a b");
        assert!(query_of("GET /favicon.ico HTTP/1.1").is_empty());
    }

    #[test]
    fn normalizes_paths_and_quotes() {
        assert_eq!(norm(""), "/");
        assert_eq!(norm("/a/b/"), "/a/b");
        assert_eq!(quote("it's"), "it\\'s");
        assert_eq!(export_of("application/vnd.google-apps.spreadsheet").unwrap().0, "xlsx");
    }
}
