//! Tauri commands: settings, sites, the local file system, connections and
//! transfers.

use crate::conn::{Conn, WalkItem};
use crate::settings::{Settings, Site, Store};
use crate::xfer::{sort_entries, Entry, Progress};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;
use tauri::{AppHandle, Manager, State};

pub struct AppState {
    pub store: Arc<Store>,
    sessions: Mutex<HashMap<String, Arc<Conn>>>,
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    next: AtomicU64,
}

impl AppState {
    pub fn new(store: Store) -> Self {
        Self { store: Arc::new(store), sessions: Mutex::new(HashMap::new()), cancels: Mutex::new(HashMap::new()), next: AtomicU64::new(1) }
    }
    fn conn(&self, id: &str) -> Result<Arc<Conn>, String> {
        self.sessions.lock().unwrap().get(id).cloned().ok_or_else(|| "NOT_CONNECTED".to_string())
    }
}

// ───────────────────────────── settings & sites ─────────────────────────────

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.store.settings()
}

#[tauri::command]
pub fn save_settings(state: State<'_, AppState>, settings: Settings) -> Result<(), String> {
    state.store.save_settings(settings)
}

/// The UI tells the backend which language to use for its messages.
#[tauri::command]
pub fn set_ui_language(lang: String) {
    crate::settings::set_english(lang == "en");
}

#[tauri::command]
pub fn get_sites(state: State<'_, AppState>) -> Vec<Site> {
    state.store.sites()
}

#[tauri::command]
pub fn save_sites(state: State<'_, AppState>, sites: Vec<Site>) -> Result<(), String> {
    state.store.save_sites(sites)
}

#[derive(Serialize)]
pub struct AppInfo {
    version: String,
    config_dir: String,
    os: String,
}

#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        config_dir: state.store.dir().display().to_string(),
        os: std::env::consts::OS.into(),
    }
}

#[tauri::command]
pub fn set_zoom(window: tauri::WebviewWindow, scale: f64) -> Result<(), String> {
    window.set_zoom(scale.clamp(0.5, 3.0)).map_err(|e| e.to_string())
}

// ───────────────────────────── local file system ─────────────────────────────

#[derive(Serialize)]
pub struct LocalHome {
    home: String,
    roots: Vec<String>,
    sep: String,
}

#[tauri::command]
pub fn local_home(app: AppHandle) -> LocalHome {
    let home = app.path().home_dir().map(|p| p.display().to_string()).unwrap_or_else(|_| "/".into());
    #[cfg(windows)]
    let roots = (b'A'..=b'Z').map(|c| format!("{}:\\", c as char)).filter(|r| std::path::Path::new(r).exists()).collect();
    #[cfg(not(windows))]
    let roots = vec!["/".to_string()];
    LocalHome { home, roots, sep: std::path::MAIN_SEPARATOR.to_string() }
}

pub(crate) fn hidden(name: &str, md: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if md.file_attributes() & 0x2 != 0 {
            return true;
        }
    }
    let _ = md;
    name.starts_with('.')
}

pub(crate) fn mtime(md: &std::fs::Metadata) -> Option<i64> {
    md.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

#[tauri::command]
pub async fn local_list(path: String, show_hidden: bool) -> Result<Vec<Entry>, String> {
    tokio::task::spawn_blocking(move || {
        if let Some((arch, inner)) = crate::archive::split(&path) {
            return crate::archive::list(&arch, &inner);
        }
        if let Some(p) = crate::diskimg::split(&path) {
            return p.list();
        }
        let mut out = vec![];
        for e in std::fs::read_dir(&path).map_err(|e| format!("{path}: {e}"))? {
            let Ok(e) = e else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(lmd) = e.metadata() else { continue };
            let link = e.file_type().map(|t| t.is_symlink()).unwrap_or(false);
            let md = if link { std::fs::metadata(e.path()).unwrap_or(lmd) } else { lmd };
            if !show_hidden && hidden(&name, &md) {
                continue;
            }
            #[cfg(unix)]
            let perms = {
                use std::os::unix::fs::PermissionsExt;
                Some(crate::xfer::mode_string(md.permissions().mode()))
            };
            #[cfg(not(unix))]
            let perms = None;
            out.push(Entry { name, dir: md.is_dir(), size: if md.is_dir() { 0 } else { md.len() }, mtime: mtime(&md), perms, link });
        }
        sort_entries(&mut out);
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn local_mkdir(path: String) -> Result<(), String> {
    if crate::archive::inside(&path) {
        return Err(crate::archive::read_only());
    }
    if let Some(p) = crate::diskimg::split(&path) {
        return p.mkdir();
    }
    std::fs::create_dir_all(&path).map_err(|e| format!("{path}: {e}"))
}

/// The folders of a tree about to be copied; existing ones are fine.
#[tauri::command]
pub async fn local_mkdirs(paths: Vec<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        for p in paths {
            let _ = local_mkdir(p);
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn local_remove(path: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        if crate::archive::split(&path).is_some_and(|(_, i)| !i.is_empty()) {
            return Err(crate::archive::read_only());
        }
        if let Some(p) = crate::diskimg::inside(&path) {
            return p.remove();
        }
        let md = std::fs::symlink_metadata(&path).map_err(|e| format!("{path}: {e}"))?;
        if md.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) }.map_err(|e| format!("{path}: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn local_rename(from: String, to: String) -> Result<(), String> {
    if crate::archive::split(&from).is_some_and(|(_, i)| !i.is_empty()) || crate::archive::inside(&to) {
        return Err(crate::archive::read_only());
    }
    match (crate::diskimg::inside(&from), crate::diskimg::inside(&to)) {
        (Some(a), Some(b)) if a.img == b.img => {
            if a.rename(&b)? {
                return Ok(());
            }
            return local_move_blocking(&from, &to);
        }
        (None, None) => {}
        _ => return local_move_blocking(&from, &to),
    }
    std::fs::rename(&from, &to).map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub struct Stat {
    exists: bool,
    dir: bool,
    size: u64,
    mtime: Option<i64>,
}

#[tauri::command]
pub fn local_stat(path: String) -> Stat {
    if let Some((arch, inner)) = crate::archive::split(&path).filter(|(_, i)| !i.is_empty()) {
        let (exists, dir, size, mtime) = crate::archive::stat(&arch, &inner);
        return Stat { exists, dir, size, mtime };
    }
    if let Some(p) = crate::diskimg::inside(&path) {
        return match p.stat() {
            Some((dir, size, mtime)) => Stat { exists: true, dir, size, mtime },
            None => Stat { exists: false, dir: false, size: 0, mtime: None },
        };
    }
    match std::fs::metadata(&path) {
        Ok(md) => Stat { exists: true, dir: md.is_dir(), size: md.len(), mtime: mtime(&md) },
        Err(_) => Stat { exists: false, dir: false, size: 0, mtime: None },
    }
}

/// Everything under a local folder ("a/b.txt" style paths), folders first.
#[tauri::command]
pub async fn local_walk(path: String) -> Result<Vec<WalkItem>, String> {
    tokio::task::spawn_blocking(move || {
        if let Some((arch, inner)) = crate::archive::split(&path) {
            return crate::archive::walk(&arch, &inner);
        }
        if let Some(p) = crate::diskimg::split(&path) {
            return p.walk();
        }
        let root = std::path::PathBuf::from(&path);
        let mut out = vec![];
        let mut stack = vec![root.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))? {
                let Ok(e) = e else { continue };
                let p = e.path();
                let Ok(md) = std::fs::metadata(&p) else { continue };
                let rel = p.strip_prefix(&root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                if md.is_dir() {
                    stack.push(p);
                }
                out.push(WalkItem { rel, dir: md.is_dir(), size: if md.is_dir() { 0 } else { md.len() }, mtime: mtime(&md) });
            }
        }
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A fresh temporary folder for editing a remote file.
#[tauri::command]
pub fn temp_dir() -> Result<String, String> {
    let n = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let p = std::env::temp_dir().join("FileStar").join(format!("{n:x}"));
    std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    Ok(p.display().to_string())
}

use std::process::Command as Proc;

fn spawn(cmd: &mut Proc) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Opens a file with its default application.
#[tauri::command]
pub fn open_path(path: String) -> Result<(), String> {
    // a file in a disk image: opened through a temporary copy (e.g. a .prg in VICE)
    let path = if crate::archive::split(&path).is_some_and(|(_, i)| !i.is_empty()) {
        crate::archive::extract_temp(&path)?
    } else {
        match crate::diskimg::inside(&path) {
            Some(_) => extract_temp(&path)?,
            None => path,
        }
    };
    #[cfg(windows)]
    return spawn(Proc::new("cmd").args(["/C", "start", ""]).arg(&path));
    #[cfg(target_os = "macos")]
    return spawn(Proc::new("open").arg(&path));
    #[cfg(not(any(windows, target_os = "macos")))]
    return spawn(Proc::new("xdg-open").arg(&path));
}

/// Shows a file (selected) or folder in the system file manager.
#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), String> {
    // in a disk image: the image file is shown
    let path = match crate::diskimg::split(&path) {
        Some(p) => p.img.display().to_string(),
        None => path,
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Only the path may be quoted: Explorer does not understand "/select,C:\a b",
        // which is what arg() makes of a path with a space.
        return spawn(Proc::new("explorer").raw_arg(format!("/select,\"{}\"", path.replace('/', "\\"))));
    }
    #[cfg(target_os = "macos")]
    return spawn(Proc::new("open").arg("-R").arg(&path));
    #[cfg(not(any(windows, target_os = "macos")))]
    return spawn(Proc::new("xdg-open").arg(std::path::Path::new(&path).parent().unwrap_or(std::path::Path::new("/"))));
}

#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("only http(s) links".into());
    }
    #[cfg(windows)]
    return spawn(Proc::new("rundll32").args(["url.dll,FileProtocolHandler", &url]));
    #[cfg(target_os = "macos")]
    return spawn(Proc::new("open").arg(&url));
    #[cfg(not(any(windows, target_os = "macos")))]
    return spawn(Proc::new("xdg-open").arg(&url));
}

// ───────────────────────────── connections ─────────────────────────────

#[derive(Serialize)]
pub struct Connected {
    session: String,
    home: String,
}

/// Opens a connection. `password` is used when the site has none saved;
/// `accept_fingerprint` trusts a new SSH host key the user has confirmed.
#[tauri::command]
pub async fn connect(app: AppHandle, state: State<'_, AppState>, site: Site, password: Option<String>, accept_fingerprint: Option<String>) -> Result<Connected, String> {
    let pass = if site.password.is_empty() { password.unwrap_or_default() } else { site.password.clone() };
    let store = state.store.clone();
    let id = format!("s{}", state.next.fetch_add(1, Ordering::Relaxed));
    let (conn, mut home) = match site.protocol.as_str() {
        // the Ultimate's files are on its plain FTP server; the REST calls go through `ultimate`
        "ftp" | "ftps" | "ftps-implicit" | "ultimate" => {
            let (c, home) = crate::ftp::Ftp::open(site.clone(), pass).await?;
            (Conn::Ftp(c), home)
        }
        "sftp" => {
            let host_key = format!("{}:{}", site.host.trim().to_lowercase(), site.port_or_default());
            let known = store.known_host(&host_key);
            let o = crate::sftp::Sftp::open(&site, &pass, known, accept_fingerprint).await?;
            if let Some(fp) = o.new_fingerprint {
                store.trust_host(&host_key, &fp)?;
            }
            (Conn::Sftp(o.conn), o.home)
        }
        "s3" => {
            let (c, home) = crate::s3::S3::open(&site, &pass).await?;
            (Conn::S3(c), home)
        }
        "onedrive" => {
            let client_id = if site.onedrive_client_id.trim().is_empty() { store.settings().onedrive_client_id } else { site.onedrive_client_id.clone() };
            let (st, id) = (store.clone(), site.id.clone());
            let save = Box::new(move |rt: &str| {
                let rt = rt.to_string();
                let _ = st.update_site(&id, |s| s.onedrive_refresh_token = rt);
            });
            (Conn::OneDrive(crate::onedrive::OneDrive::open(&client_id, &site.onedrive_refresh_token, save).await?), "/".into())
        }
        "gdrive" => (Conn::GDrive(crate::gdrive::GDrive::open(&site.gdrive_client_id, &site.gdrive_client_secret, &site.gdrive_refresh_token).await?), "/".into()),
        "smb" => {
            let (c, home) = crate::smb::Smb::open(&site, &pass).await?;
            (Conn::Smb(c), home)
        }
        "nextsd" => {
            let (c, home) = crate::nextsd::NextSd::open(&site, &store.settings().hdfmonkey).await?;
            (Conn::NextSd(c), home)
        }
        "cbm" => {
            let (c, home) = crate::cbm::Cbm::open(&site.disk_image).await?;
            (Conn::Cbm(c), home)
        }
        "adf" => {
            let (c, home) = crate::diskimg::Amiga::open(&site.disk_image).await?;
            (Conn::Amiga(c), home)
        }
        "agon" => {
            let (c, home) = crate::agon::Agon::open(&site, Some(app.clone()), id.clone()).await?;
            (Conn::Agon(c), home)
        }
        "next" => {
            let (c, home) = crate::next::Next::open(&site, Some(app.clone()), id.clone()).await?;
            (Conn::Next(c), home)
        }
        "local" => {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| h.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
            let (c, home) = crate::local::Local::open(state.store.clone(), &home);
            (Conn::Local(c), home)
        }
        p => return Err(format!("unknown protocol: {p}")),
    };
    if !site.remote_dir.trim().is_empty() && site.protocol != "agon" {
        home = site.remote_dir.trim().to_string();
        if site.protocol == "local" {
            home = crate::local::pane_path(&home);
        }
    }
    state.sessions.lock().unwrap().insert(id.clone(), Arc::new(conn));
    Ok(Connected { session: id, home })
}

#[tauri::command]
pub async fn disconnect(state: State<'_, AppState>, session: String) -> Result<(), String> {
    let c = state.sessions.lock().unwrap().remove(&session);
    if let Some(c) = c {
        c.close().await;
    }
    Ok(())
}

#[tauri::command]
pub async fn remote_list(state: State<'_, AppState>, session: String, path: String) -> Result<Vec<Entry>, String> {
    state.conn(&session)?.list(&path).await
}

#[tauri::command]
pub async fn remote_walk(state: State<'_, AppState>, session: String, path: String) -> Result<Vec<WalkItem>, String> {
    state.conn(&session)?.walk(&path).await
}

#[tauri::command]
pub async fn remote_mkdir(state: State<'_, AppState>, session: String, path: String) -> Result<(), String> {
    state.conn(&session)?.mkdir(&path).await
}

#[tauri::command]
pub async fn remote_remove(state: State<'_, AppState>, session: String, path: String, dir: bool) -> Result<(), String> {
    state.conn(&session)?.remove(&path, dir).await
}

/// A REST call to a Commodore Ultimate (run, mount, reset, status…).
#[tauri::command]
pub async fn ultimate(site: Site, req: crate::ultimate::Req) -> Result<serde_json::Value, String> {
    crate::ultimate::call(&site, req).await
}

#[tauri::command]
pub async fn remote_rename(state: State<'_, AppState>, session: String, from: String, to: String, dir: bool) -> Result<(), String> {
    state.conn(&session)?.rename(&from, &to, dir).await
}

fn cbm_of(conn: &Conn) -> Result<&crate::cbm::Cbm, String> {
    match conn {
        Conn::Cbm(c) => Ok(c),
        _ => Err("not a Commodore disk image".into()),
    }
}

/// The directory of a Commodore disk image, for the PETSCII editor.
#[tauri::command]
pub async fn cbm_dir_read(state: State<'_, AppState>, session: String) -> Result<crate::cbm::DirInfo, String> {
    let conn = state.conn(&session)?;
    cbm_of(&conn)?.dir_info().await
}

/// Saves the directory made in the editor; returns it as read back.
#[tauri::command]
pub async fn cbm_dir_write(state: State<'_, AppState>, session: String, dir: crate::cbm::DirInfo) -> Result<crate::cbm::DirInfo, String> {
    let conn = state.conn(&session)?;
    cbm_of(&conn)?.set_dir(dir).await
}

/// The directory of a local disk image (the local pane), for the PETSCII editor.
#[tauri::command]
pub async fn cbm_dir_read_path(path: String) -> Result<crate::cbm::DirInfo, String> {
    tokio::task::spawn_blocking(move || {
        let (img, _) = crate::cbm::split_local(&path).ok_or("not a disk image")?;
        crate::cbm::local_read(&img, |i| i.dir_info())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn cbm_dir_write_path(path: String, dir: crate::cbm::DirInfo) -> Result<crate::cbm::DirInfo, String> {
    tokio::task::spawn_blocking(move || {
        let (img, _) = crate::cbm::split_local(&path).ok_or("not a disk image")?;
        crate::cbm::local_change(&img, |i| {
            i.set_dir(&dir)?;
            i.dir_info()
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A new, empty disk image. `kind`: d64 | d71 | d81; `name` and `id` are PETSCII bytes.
#[tauri::command]
pub fn cbm_create(path: String, kind: String, name: Vec<u8>, id: Vec<u8>) -> Result<(), String> {
    crate::cbm::create(&path, &kind, &name, &id)
}

/// Name, file system and free blocks of an Amiga disk image tab (`path`: in which partition).
#[tauri::command]
pub async fn adf_info(state: State<'_, AppState>, session: String, path: String) -> Result<crate::adf::Info, String> {
    match &*state.conn(&session)? {
        Conn::Amiga(c) => c.info(&path).await,
        _ => Err("not an Amiga disk image".into()),
    }
}

/// The same for a local image; `path` may also be a folder in it.
#[tauri::command]
pub async fn adf_info_path(path: String) -> Result<crate::adf::Info, String> {
    tokio::task::spawn_blocking(move || {
        crate::diskimg::split(&path).ok_or("not a disk image")?.info()
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A new, empty Amiga disk image: OFS or FFS, 880 KB or (`hd`) 1.76 MB.
#[tauri::command]
pub fn adf_create(path: String, name: String, ffs: bool, hd: bool) -> Result<(), String> {
    crate::adf::create(&path, &name, ffs, hd)
}

/// A new, empty Amiga hard disk image of `mb` megabytes with one FFS partition.
#[tauri::command]
pub async fn hdf_create(path: String, name: String, mb: u32) -> Result<(), String> {
    tokio::task::spawn_blocking(move || crate::hdf::create(&path, &name, mb)).await.map_err(|e| e.to_string())?
}

/// One file transfer; progress arrives as `xfer` events with this `id`.
/// `direction`: "down" (remote → local) or "up".
#[tauri::command]
pub async fn transfer(
    app: AppHandle,
    state: State<'_, AppState>,
    session: String,
    id: String,
    direction: String,
    local: String,
    remote: String,
    size: u64,
) -> Result<u64, String> {
    let conn = state.conn(&session)?;
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancels.lock().unwrap().insert(id.clone(), cancel.clone());
    let p = Progress::new(Some(app), id.clone(), size, cancel);
    let r = transfer_one(&conn, &direction, &local, &remote, p.clone()).await;
    p.emit(true);
    state.cancels.lock().unwrap().remove(&id);
    r.map(|_| p.done())
}

async fn transfer_one(conn: &Conn, direction: &str, local: &str, remote: &str, p: Progress) -> Result<(), String> {
    // a file in an archive: uploaded from a temporary copy; nothing is written into one
    if crate::archive::split(local).is_some_and(|(_, i)| !i.is_empty()) {
        if direction == "down" {
            return Err(crate::archive::read_only());
        }
        let l = local.to_string();
        let tmp = tokio::task::spawn_blocking(move || crate::archive::extract_temp(&l)).await.map_err(|e| e.to_string())??;
        let r = conn.upload(&tmp, remote, p).await;
        if let Some(d) = std::path::Path::new(&tmp).parent() {
            let _ = std::fs::remove_dir_all(d);
        }
        return r;
    }
    if direction == "down" && crate::diskimg::split(local).is_none() {
        if let Some(dir) = std::path::Path::new(local).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    let Some(place) = crate::diskimg::inside(local) else {
        return if direction == "down" { conn.download(remote, local, p).await } else { conn.upload(local, remote, p).await };
    };
    let tmp = std::path::PathBuf::from(temp_dir()?).join(place.name()).display().to_string();
    let r = if direction == "down" {
        match conn.download(remote, &tmp, p).await {
            Ok(()) => std::fs::read(&tmp).map_err(|e| e.to_string()).and_then(|b| place.write(&b, file_mtime(&tmp))),
            Err(e) => Err(e),
        }
    } else {
        match extract_place(&place, std::path::Path::new(&tmp)) {
            Ok(_) => conn.upload(&tmp, remote, p).await,
            Err(e) => Err(e),
        }
    };
    if let Some(d) = std::path::Path::new(&tmp).parent() {
        let _ = std::fs::remove_dir_all(d);
    }
    r
}

#[derive(serde::Deserialize)]
pub struct BatchFile {
    local: String,
    remote: String,
}

/// A file of a batch that could not be transferred.
#[derive(Serialize)]
pub struct BatchError {
    /// Its place in the batch.
    index: usize,
    error: String,
}

/// Many files as one transfer, for sources with a lot of small ones (Amiga hard
/// disks). A file that fails does not stop the rest; the failed ones are returned.
#[tauri::command]
pub async fn transfer_batch(app: AppHandle, state: State<'_, AppState>, session: String, id: String, direction: String, files: Vec<BatchFile>, size: u64) -> Result<Vec<BatchError>, String> {
    let conn = state.conn(&session)?;
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancels.lock().unwrap().insert(id.clone(), cancel.clone());
    let p = Progress::new(Some(app), id.clone(), size, cancel);
    let mut failed = vec![];
    for (index, f) in files.iter().enumerate() {
        if p.cancelled() {
            break;
        }
        if let Err(error) = transfer_one(&conn, &direction, &f.local, &f.remote, p.clone()).await {
            failed.push(BatchError { index, error });
        }
    }
    p.emit(true);
    state.cancels.lock().unwrap().remove(&id);
    p.check().map(|_| failed)
}

/// Thumbnail of a local image (data URL).
#[tauri::command]
pub async fn local_thumb(path: String, size: u32) -> Result<String, String> {
    if crate::archive::inside(&path) {
        return Err("in an archive".into());
    }
    tokio::task::spawn_blocking(move || crate::thumb::make(std::path::Path::new(&path), size)).await.map_err(|e| e.to_string())?
}

/// Thumbnail of a remote image: downloaded once to a cache folder (named after
/// the site, path, size and date), then made like a local one.
#[tauri::command]
pub async fn remote_thumb(state: State<'_, AppState>, session: String, server: String, path: String, file_size: u64, mtime: i64, size: u32) -> Result<String, String> {
    let conn = state.conn(&session)?;
    if let Conn::Local(_) = &*conn {
        let p = crate::local::native(&path).ok_or("not a file")?;
        return tokio::task::spawn_blocking(move || crate::thumb::make(&p, size)).await.map_err(|e| e.to_string())?;
    }
    if file_size > crate::thumb::MAX_REMOTE {
        return Err("too large".into());
    }
    let cached = crate::thumb::cache_file(&server, &path, file_size, mtime);
    if !cached.exists() {
        if let Some(dir) = cached.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let part = cached.with_extension("part");
        let p = Progress::new(None, String::new(), file_size, Arc::new(AtomicBool::new(false)));
        conn.download(&path, &part.display().to_string(), p).await?;
        std::fs::rename(&part, &cached).map_err(|e| e.to_string())?;
    }
    tokio::task::spawn_blocking(move || crate::thumb::make(&cached, size)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn cancel_transfer(state: State<'_, AppState>, id: String) {
    if let Some(c) = state.cancels.lock().unwrap().get(&id) {
        c.store(true, Ordering::Relaxed);
    }
}

#[tauri::command]
pub async fn onedrive_device_start(client_id: String) -> Result<crate::onedrive::DeviceCode, String> {
    crate::onedrive::device_start(&client_id).await
}

#[tauri::command]
pub async fn onedrive_device_poll(client_id: String, device_code: String) -> Result<crate::onedrive::PollResult, String> {
    crate::onedrive::device_poll(&client_id, &device_code).await
}

/// Signs in to Google Drive in the browser; waits until it comes back.
#[tauri::command]
pub async fn gdrive_sign_in(client_id: String, client_secret: String) -> Result<crate::gdrive::SignIn, String> {
    crate::gdrive::sign_in(&client_id, &client_secret, |url| open_url(url.to_string())).await
}

/// SMB servers on the local network (Bonjour and Windows network discovery).
#[tauri::command]
pub async fn smb_discover() -> Vec<crate::discover::Found> {
    crate::discover::smb_servers(std::time::Duration::from_secs(3)).await
}

// ───────────────────────────── ZX Spectrum Next (Wi-Fi) ─────────────────────────────

/// This computer's addresses, for `.sync5 <address>` on the Next; the likely one first.
#[tauri::command]
pub fn next_addresses() -> Vec<String> {
    crate::next::addresses()
}

/// `connect` waits until the Next calls: this ends the waiting of a site.
#[tauri::command]
pub fn next_cancel_wait(site: String) {
    crate::next::cancel_wait(&site);
}

/// Writes the `.sync5` dot command to the Next's SD card (`dir` is its root).
#[tauri::command]
pub async fn next_save_kit(dir: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || crate::next::save_kit(std::path::Path::new(&dir))).await.map_err(|e| e.to_string())?
}

// ───────────────────────────── Agon ─────────────────────────────

/// The serial ports, the ones that look like an Agon (CH340) first.
#[tauri::command]
pub async fn agon_ports() -> Vec<crate::agon::PortInfo> {
    tokio::task::spawn_blocking(crate::agon::ports).await.unwrap_or_default()
}

/// Writes the Agon programs (bin/recv.bin, bin/sendhex.bin) and, if asked,
/// the console line of autoexec.txt into a folder: the SD card's root.
#[tauri::command]
pub async fn agon_save_kit(dir: String, autoexec: bool) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || crate::agon::save_kit(std::path::Path::new(&dir), autoexec)).await.map_err(|e| e.to_string())?
}

fn agon_of(conn: &Conn) -> Result<&crate::agon::Agon, String> {
    match conn {
        Conn::Agon(c) => Ok(c),
        _ => Err("not an Agon".into()),
    }
}

/// A file of an Agon batch: on this computer, and where it goes on the Agon.
#[derive(serde::Deserialize)]
pub struct AgonFile {
    local: String,
    remote: String,
}

/// The contents of a local file, also one in an archive or a disk image.
fn read_local(path: &str) -> Result<Vec<u8>, String> {
    if crate::archive::split(path).is_some_and(|(_, i)| !i.is_empty()) {
        let tmp = crate::archive::extract_temp(path)?;
        let r = std::fs::read(&tmp).map_err(|e| format!("{path}: {e}"));
        if let Some(d) = std::path::Path::new(&tmp).parent() {
            let _ = std::fs::remove_dir_all(d);
        }
        return r;
    }
    if let Some(p) = crate::diskimg::inside(path) {
        return p.read().map(|(b, _)| b);
    }
    std::fs::read(path).map_err(|e| format!("{path}: {e}"))
}

/// Sends files to the Agon as one YMODEM batch; progress arrives as `xfer`
/// events with this `id` (the total of the files).
#[tauri::command]
pub async fn agon_send(app: AppHandle, state: State<'_, AppState>, session: String, id: String, files: Vec<AgonFile>) -> Result<u64, String> {
    let conn = state.conn(&session)?;
    let agon = agon_of(&conn)?;
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancels.lock().unwrap().insert(id.clone(), cancel.clone());
    let p = Progress::new(Some(app), id.clone(), 0, cancel);
    let out = tokio::task::spawn_blocking(move || {
        files.into_iter().map(|f| Ok(crate::agon::Outgoing { data: read_local(&f.local)?, remote: f.remote })).collect::<Result<Vec<_>, String>>()
    })
    .await
    .map_err(|e| e.to_string())?;
    let r = match out {
        Ok(out) => agon.send(out, p.clone()).await,
        Err(e) => Err(e),
    };
    p.emit(true);
    state.cancels.lock().unwrap().remove(&id);
    r.map(|_| p.done())
}

/// What the Agon has printed so far (console mode, boot messages).
#[tauri::command]
pub fn agon_console(state: State<'_, AppState>, session: String) -> Result<String, String> {
    let conn = state.conn(&session)?;
    Ok(agon_of(&conn)?.log_text())
}

/// Starts a program of the Agon's SD card (console mode), in its folder.
#[tauri::command]
pub async fn agon_run(state: State<'_, AppState>, session: String, path: String, args: Option<String>) -> Result<(), String> {
    let conn = state.conn(&session)?;
    agon_of(&conn)?.run(&path, args.as_deref().unwrap_or("")).await
}

/// The Agon site's settings changed while connected: true if only a new
/// connection applies them (console mode or the port changed).
#[tauri::command]
pub fn agon_update(state: State<'_, AppState>, session: String, site: crate::settings::Site) -> Result<bool, String> {
    let conn = state.conn(&session)?;
    Ok(agon_of(&conn)?.update(&site))
}

/// A file copied on the Agon itself (MOS copy), not through this computer.
#[tauri::command]
pub async fn agon_copy(state: State<'_, AppState>, session: String, from: String, to: String) -> Result<(), String> {
    let conn = state.conn(&session)?;
    agon_of(&conn)?.copy(&from, &to).await
}

/// Puts recv.bin and sendhex.bin in the Agon's /bin over the cable.
#[tauri::command]
pub async fn agon_install_kit(state: State<'_, AppState>, session: String) -> Result<(), String> {
    let conn = state.conn(&session)?;
    agon_of(&conn)?.install_kit().await
}

/// Resets the Agon; gives the folder MOS is in after the boot.
#[tauri::command]
pub async fn agon_reset(state: State<'_, AppState>, session: String) -> Result<String, String> {
    let conn = state.conn(&session)?;
    agon_of(&conn)?.reset().await
}

/// A key that is not a character ("escape", "ctrl-c").
#[tauri::command]
pub async fn agon_key(state: State<'_, AppState>, session: String, key: String) -> Result<(), String> {
    let conn = state.conn(&session)?;
    tokio::task::spawn_blocking(move || agon_of(&conn)?.key(&key)).await.map_err(|e| e.to_string())?
}

/// Whether a program (or a typed command) runs on the Agon.
#[tauri::command]
pub fn agon_running(state: State<'_, AppState>, session: String) -> Result<bool, String> {
    let conn = state.conn(&session)?;
    Ok(agon_of(&conn)?.running())
}

/// A command line typed on the Agon (console mode).
#[tauri::command]
pub async fn agon_type(state: State<'_, AppState>, session: String, line: String) -> Result<(), String> {
    let conn = state.conn(&session)?;
    tokio::task::spawn_blocking(move || agon_of(&conn)?.type_line(&line)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn gdrive_sign_in_cancel() {
    crate::gdrive::sign_in_cancel();
}

// ───────────────────────────── windows ─────────────────────────────

pub fn window_state_flags() -> tauri_plugin_window_state::StateFlags {
    tauri_plugin_window_state::StateFlags::all() & !tauri_plugin_window_state::StateFlags::VISIBLE
}

/// Text on the system clipboard (empty when there is none).
#[tauri::command]
pub async fn clipboard_text() -> Result<String, String> {
    tokio::task::spawn_blocking(|| {
        let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
        Ok(cb.get_text().unwrap_or_default())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Files copied in Explorer / Finder (CF_HDROP / file URLs).
#[tauri::command]
pub async fn clipboard_files() -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(|| {
        let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
        Ok(cb.get().file_list().map(|v| v.into_iter().map(|p| p.display().to_string()).collect()).unwrap_or_default())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Puts local files on the system clipboard, so they can be pasted in Explorer / Finder too.
#[tauri::command]
pub async fn clipboard_set_files(paths: Vec<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        // files in a disk image go to the clipboard as temporary copies
        let paths = paths.into_iter().map(|p| if crate::diskimg::inside(&p).is_some() { extract_temp(&p) } else { Ok(p) }).collect::<Result<Vec<_>, _>>()?;
        let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
        cb.set().file_list(&paths).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A file or folder of a disk image copied to a fresh temporary folder, under its own name.
fn extract_temp(path: &str) -> Result<String, String> {
    let p = crate::diskimg::inside(path).ok_or("not in a disk image")?;
    let out = std::path::PathBuf::from(temp_dir()?).join(p.name());
    copy_image(path, &out.display().to_string())?;
    Ok(out.display().to_string())
}

/// Writes a file of a disk image to the file system, with its date.
pub(crate) fn extract_place(p: &crate::diskimg::Place, out: &std::path::Path) -> Result<u64, String> {
    let (bytes, mtime) = p.read()?;
    std::fs::write(out, &bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    crate::archive::set_mtime(out, mtime);
    Ok(bytes.len() as u64)
}

fn file_mtime(path: &str) -> Option<i64> {
    std::fs::metadata(path).ok().and_then(|m| mtime(&m))
}

/// Copies a file or folder between a disk image and the file system (or two images).
fn copy_image(from: &str, to: &str) -> Result<(), String> {
    let (src, dst) = (crate::diskimg::inside(from), crate::diskimg::inside(to));
    let dir = match &src {
        Some(p) => p.stat().is_some_and(|s| s.0),
        None => std::path::Path::new(from).is_dir(),
    };
    if !dir {
        return match (&src, &dst) {
            (Some(s), Some(d)) => s.read().and_then(|(b, t)| d.write(&b, t)),
            (Some(s), None) => extract_place(s, std::path::Path::new(to)).map(|_| ()),
            (None, Some(d)) => std::fs::read(from).map_err(|e| format!("{from}: {e}")).and_then(|b| d.write(&b, file_mtime(from))),
            (None, None) => std::fs::copy(from, to).map(|_| ()).map_err(|e| format!("{from}: {e}")),
        };
    }
    if let (Some(s), Some(d)) = (&src, &dst) {
        if s.img == d.img && format!("{}/", d.inner.to_lowercase()).starts_with(&format!("{}/", s.inner.to_lowercase())) {
            return Err(crate::settings::tr("Egy mappa nem másolható önmagába", "A folder cannot be copied into itself"));
        }
    }
    let names: Vec<String> = match &src {
        Some(p) => p.list()?.into_iter().map(|e| e.name).collect(),
        None => std::fs::read_dir(from).map_err(|e| format!("{from}: {e}"))?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
    };
    match &dst {
        Some(d) => d.mkdir()?,
        None => std::fs::create_dir_all(to).map_err(|e| format!("{to}: {e}"))?,
    }
    let at = |dir: &str, n: &str| std::path::Path::new(dir).join(n).display().to_string();
    names.iter().try_for_each(|n| copy_image(&at(from, n), &at(to, n)))
}

fn remove_local(path: &str) -> Result<(), String> {
    if let Some(p) = crate::diskimg::inside(path) {
        return p.remove();
    }
    let p = std::path::Path::new(path);
    if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }.map_err(|e| format!("{path}: {e}"))
}

fn local_move_blocking(from: &str, to: &str) -> Result<(), String> {
    copy_image(from, to)?;
    remove_local(from)
}

/// Copies a local file or folder (with everything in it) to `to`.
pub fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
    let (a, b) = (from.display().to_string(), to.display().to_string());
    if crate::diskimg::inside(&a).is_some() || crate::diskimg::inside(&b).is_some() {
        return copy_image(&a, &b);
    }
    let md = std::fs::metadata(from).map_err(|e| format!("{}: {e}", from.display()))?;
    if !md.is_dir() {
        std::fs::copy(from, to).map_err(|e| format!("{}: {e}", from.display()))?;
        return Ok(());
    }
    // a folder cannot be copied into itself
    if let (Ok(a), Ok(b)) = (from.canonicalize(), to.parent().map(|p| p.canonicalize()).unwrap_or_else(|| Err(std::io::ErrorKind::NotFound.into()))) {
        if b.starts_with(&a) {
            return Err(crate::settings::tr("Egy mappa nem másolható önmagába", "A folder cannot be copied into itself"));
        }
    }
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for e in std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
        let e = e.map_err(|e| e.to_string())?;
        copy_tree(&e.path(), &to.join(e.file_name()))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn local_copy(from: String, to: String) -> Result<(), String> {
    if crate::archive::inside(&to) {
        return Err(crate::archive::read_only());
    }
    if let Some((arch, inner)) = crate::archive::split(&from).filter(|(_, i)| !i.is_empty()) {
        if crate::diskimg::inside(&to).is_some() {
            // from an archive into a disk image: through a temporary copy
            return tokio::task::spawn_blocking(move || {
                let tmp = std::path::PathBuf::from(crate::archive::extract_temp(&from)?);
                let r = copy_tree(&tmp, std::path::Path::new(&to));
                if let Some(d) = tmp.parent() {
                    let _ = std::fs::remove_dir_all(d);
                }
                r
            })
            .await
            .map_err(|e| e.to_string())?;
        }
        return tokio::task::spawn_blocking(move || crate::archive::extract(&arch, &inner, std::path::Path::new(&to))).await.map_err(|e| e.to_string())?;
    }
    tokio::task::spawn_blocking(move || copy_tree(std::path::Path::new(&from), std::path::Path::new(&to)))
        .await
        .map_err(|e| e.to_string())?
}

/// Moves a local file or folder; across drives it is copied, then removed.
#[tauri::command]
pub async fn local_move(from: String, to: String) -> Result<(), String> {
    if crate::archive::split(&from).is_some_and(|(_, i)| !i.is_empty()) || crate::archive::inside(&to) {
        return Err(crate::archive::read_only());
    }
    tokio::task::spawn_blocking(move || {
        let (a, b) = (crate::diskimg::inside(&from), crate::diskimg::inside(&to));
        if let (Some(a), Some(b)) = (&a, &b) {
            if a.move_to(b)? {
                return Ok(());
            }
        }
        if a.is_some() || b.is_some() {
            return local_move_blocking(&from, &to);
        }
        if std::fs::rename(&from, &to).is_ok() {
            return Ok(());
        }
        let src = std::path::Path::new(&from);
        copy_tree(src, std::path::Path::new(&to))?;
        if src.is_dir() { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) }.map_err(|e| format!("{from}: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Creates a window declared in tauri.conf.json (with `create: false`).
pub fn create_window(app: &AppHandle, label: &str) -> Result<(), String> {
    let cfg = app.config().app.windows.iter().find(|w| w.label == label).cloned().ok_or_else(|| format!("no '{label}' window"))?;
    tauri::WebviewWindowBuilder::from_config(app, &cfg).and_then(|b| b.build()).map(|_| ()).map_err(|e| e.to_string())
}

static SPLASH_DONE: AtomicBool = AtomicBool::new(false);

/// Shows the main window and closes the splash (called by the UI when ready,
/// and as a fallback when the splash is closed by hand).
pub fn finish_splash(app: &AppHandle) {
    let Some(main) = app.get_webview_window("main") else { return };
    if SPLASH_DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = main.show();
    {
        use tauri_plugin_window_state::WindowExt;
        let _ = main.restore_state(window_state_flags());
    }
    let _ = main.set_focus();
    if let Some(s) = app.get_webview_window("splashscreen") {
        let _ = s.close();
    }
}

// ───────────────────────────── files opened from the system ─────────────────────────────

/// Disk images given to FileStar by the system (double-click, "Open with", the
/// command line), waiting for the UI to take them.
static OPEN_FILES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The arguments that are disk images (.d64 / .d71 / .d81 / .adf / .hdf / .vhd) FileStar can open.
pub fn disk_images<I: IntoIterator<Item = String>>(args: I) -> Vec<String> {
    args.into_iter()
        .filter(|a| crate::diskimg::is_image(a))
        .filter(|a| std::path::Path::new(a).is_file())
        .collect()
}

/// Queues files for the UI and tells it (it may not be listening yet: it also
/// asks with `take_open_files` when it starts).
pub fn open_files(app: &AppHandle, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    OPEN_FILES.lock().unwrap().extend(paths);
    if let Some(w) = app.get_webview_window("main") {
        use tauri::Emitter;
        let _ = w.emit("open-files", ());
        if SPLASH_DONE.load(Ordering::SeqCst) {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

#[tauri::command]
pub fn take_open_files() -> Vec<String> {
    std::mem::take(&mut *OPEN_FILES.lock().unwrap())
}

/// Files another app (GitStar) asks FileStar to upload: `filestar --upload <base folder> <file>...`.
/// The UI asks where to; the paths under `base` keep their folders on the server.
#[derive(Serialize, Clone)]
pub struct UploadRequest {
    pub base: String,
    pub files: Vec<String>,
}

static UPLOADS: Mutex<Vec<UploadRequest>> = Mutex::new(Vec::new());

/// `--upload <base> <files…>` in the command line, if it is one.
pub fn upload_request<I: IntoIterator<Item = String>>(args: I) -> Option<UploadRequest> {
    let mut it = args.into_iter().skip_while(|a| a != "--upload");
    it.next()?;
    let base = it.next()?;
    let files: Vec<String> = it.filter(|f| std::path::Path::new(f).is_file()).collect();
    (!files.is_empty()).then_some(UploadRequest { base, files })
}

/// Queues an upload request for the UI and tells it (it also asks with `take_uploads` when it starts).
pub fn request_upload(app: &AppHandle, req: UploadRequest) {
    UPLOADS.lock().unwrap().push(req);
    if let Some(w) = app.get_webview_window("main") {
        use tauri::Emitter;
        let _ = w.emit("upload-request", ());
        if SPLASH_DONE.load(Ordering::SeqCst) {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

#[tauri::command]
pub fn take_uploads() -> Vec<UploadRequest> {
    std::mem::take(&mut *UPLOADS.lock().unwrap())
}

/// How long the splash screen stays on screen at least (as in GitStar).
pub const SPLASH_TIME: std::time::Duration = std::time::Duration::from_secs(3);
static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Called at start-up: the splash time is counted from here.
pub fn mark_start() {
    let _ = STARTED.set(std::time::Instant::now());
}

#[tauri::command]
pub async fn ui_ready(app: AppHandle) {
    // the UI is usually ready long before: the splash stays for SPLASH_TIME
    let shown = STARTED.get().map(|s| s.elapsed()).unwrap_or_default();
    tokio::time::sleep(SPLASH_TIME.saturating_sub(shown)).await;
    finish_splash(&app);
}

// ───────────────────────────── AI ─────────────────────────────

#[derive(Serialize)]
pub struct AiResult {
    pub text: String,
    pub truncated: bool,
}

/// Earlier questions and answers of the AI panel, for follow-up questions.
#[derive(serde::Deserialize, Default)]
pub struct Turn {
    pub q: String,
    pub a: String,
}

/// Analyses the comparison of a local and a remote folder (made by the UI: names,
/// sizes, dates and the result per file; no file contents).
#[tauri::command]
pub async fn ai_folder(state: State<'_, AppState>, report: String, question: Option<String>, history: Option<Vec<Turn>>) -> Result<AiResult, String> {
    use crate::settings::tr;
    let cfg = state.store.settings();
    if !cfg.ai_enabled {
        return Err(tr("Az AI funkciók ki vannak kapcsolva (Beállítások → AI).", "The AI features are switched off (Settings → AI)."));
    }
    let (body, truncated) = crate::ai::cut_diff(&report, &cfg.ai_provider);
    let mut user = format!("<compare>\n{body}\n</compare>\n");
    if truncated {
        user.push_str("\nNote: the report was cut because of its size; say so if it matters.\n");
    }
    for t in history.unwrap_or_default() {
        user.push_str("\n\nEarlier request: ");
        user.push_str(if t.q.is_empty() { crate::ai::FOLDER_DEFAULT_ASK } else { &t.q });
        user.push_str("\nYour earlier answer:\n");
        user.push_str(&t.a);
    }
    match question.filter(|q| !q.trim().is_empty()) {
        Some(q) => {
            user.push_str("\n\nRequest: ");
            user.push_str(&q);
        }
        None => {
            user.push_str("\n\n");
            user.push_str(crate::ai::FOLDER_DEFAULT_ASK);
        }
    }
    let text = crate::ai::complete(crate::ai::AiRequest {
        provider: &cfg.ai_provider,
        api_key: cfg.ai_key(),
        model: cfg.ai_model_id(),
        system: crate::ai::folder_system(&cfg.ai_language),
        user,
        effort: "medium",
        max_tokens: 16000,
    })
    .await?;
    Ok(AiResult { text, truncated })
}

/// The Stop button of the AI panel.
#[tauri::command]
pub fn ai_cancel() {
    crate::ai::cancel();
}

/// Settings → AI → Test: a tiny request with the values typed in the dialog.
#[tauri::command]
pub async fn ai_test(provider: String, api_key: String, model: String) -> Result<String, String> {
    let started = std::time::Instant::now();
    let text = crate::ai::complete(crate::ai::AiRequest {
        provider: &provider,
        api_key: &api_key,
        model: &model,
        system: "You are a connection test. Answer with exactly: OK".to_string(),
        user: "Connection test. Answer with exactly: OK".to_string(),
        effort: "low",
        max_tokens: 200,
    })
    .await?;
    let first: String = text.lines().next().unwrap_or("").chars().take(80).collect();
    Ok(format!("{model} · {} ms · „{first}”", started.elapsed().as_millis()))
}

/// Unpacks a whole archive. `to`: the target folder; empty = a folder named
/// after the archive next to it. Returns the folder.
#[tauri::command]
pub async fn archive_extract(path: String, to: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        let (arch, inner) = crate::archive::split(&path).ok_or("not an archive")?;
        let dst = if to.is_empty() { crate::archive::default_folder(&arch) } else { std::path::PathBuf::from(&to) };
        crate::archive::extract(&arch, &inner, &dst)?;
        Ok(dst.display().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod upload_tests {
    use super::upload_request;

    #[test]
    fn upload_request_from_the_command_line() {
        let dir = std::env::temp_dir().join(format!("filestar-up-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("www")).unwrap();
        let f = dir.join("www/index.html");
        std::fs::write(&f, "x").unwrap();
        let base = dir.display().to_string();
        let file = f.display().to_string();
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let r = upload_request(args(&["filestar", "--upload", &base, &file, "/nope/missing.txt"])).unwrap();
        assert_eq!(r.base, base);
        assert_eq!(r.files, vec![file.clone()]);
        assert!(upload_request(args(&["filestar", &file])).is_none());
        assert!(upload_request(args(&["filestar", "--upload", &base])).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
