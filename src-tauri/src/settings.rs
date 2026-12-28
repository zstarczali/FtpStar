//! Settings, saved sites and trusted SSH host keys, each a JSON file in the
//! app's configuration folder.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Language of backend messages (errors shown in the UI). Set by the UI.
static ENGLISH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_english(on: bool) {
    ENGLISH.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Picks the Hungarian or the English text.
pub fn tr(hu: &str, en: &str) -> String {
    if ENGLISH.load(std::sync::atomic::Ordering::Relaxed) { en.to_string() } else { hu.to_string() }
}

/// Network timeout in seconds (Settings → General), read by every protocol.
static NET_TIMEOUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(30);

/// How long a connection attempt or a stalled read / write may take.
pub fn net_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(NET_TIMEOUT.load(std::sync::atomic::Ordering::Relaxed))
}

fn apply_timeout(secs: u32) {
    NET_TIMEOUT.store(secs.clamp(5, 600) as u64, std::sync::atomic::Ordering::Relaxed);
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub ui_language: String,
    pub theme: String,
    pub font_size: u32,
    pub zoom: f64,
    pub show_hidden: bool,
    pub confirm_delete: bool,
    /// What to do when the target file exists: ask | overwrite | skip | newer
    pub overwrite: String,
    /// Parallel transfers per connection (each gets its own connection).
    pub parallel: u32,
    /// Azure app (public client) id for the OneDrive sign-in.
    /// Legacy: the one OneDrive client id of older versions. Now every site has its
    /// own; this is only the fallback for sites saved before that.
    pub onedrive_client_id: String,
    /// Open tabs (site ids) restored at start.
    pub open_sites: Vec<String>,
    pub last_local_dir: String,
    /// Small UI preferences of the frontend (column widths, panel sizes…).
    pub ui: BTreeMap<String, serde_json::Value>,
    /// Network timeout in seconds: connecting, and a read / write that stalls.
    pub timeout: u32,
    /// hdfmonkey executable (ZX Spectrum Next SD images); empty = the bundled one
    pub hdfmonkey: String,
    /// Folder with the installers (empty = update::UPDATE_SERVER_DEFAULT)
    pub update_server: String,
    /// Look for a new version at start
    pub update_check: bool,
    /// Version the user chose to skip
    pub update_skip: String,
    /// AI features on / off (off: no AI provider is ever called)
    pub ai_enabled: bool,
    /// "anthropic" | "deepseek" | "claude-cli" | "ollama"
    pub ai_provider: String,
    pub claude_cli_path: String,
    pub anthropic_api_key: String,
    pub ai_model: String,
    pub deepseek_api_key: String,
    pub deepseek_model: String,
    /// Ollama server address (empty = http://localhost:11434)
    pub ollama_url: String,
    /// Local model run by Ollama, e.g. "qwen3:30b-a3b"
    pub ollama_model: String,
    /// Context window asked from Ollama (tokens)
    pub ollama_ctx: u32,
    /// Language of the AI answers: "hu" | "en"
    pub ai_language: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ui_language: "auto".into(),
            theme: "dark".into(),
            font_size: 13,
            zoom: 1.0,
            show_hidden: false,
            confirm_delete: true,
            overwrite: "ask".into(),
            parallel: 2,
            onedrive_client_id: String::new(),
            open_sites: vec![],
            last_local_dir: String::new(),
            ui: BTreeMap::new(),
            timeout: 30,
            hdfmonkey: String::new(),
            update_server: String::new(),
            update_check: true,
            update_skip: String::new(),
            ai_enabled: false,
            ai_provider: "anthropic".into(),
            claude_cli_path: String::new(),
            anthropic_api_key: String::new(),
            ai_model: "claude-opus-5-5".into(),
            deepseek_api_key: String::new(),
            deepseek_model: "deepseek-flash".into(),
            ollama_url: String::new(),
            ollama_model: String::new(),
            ollama_ctx: crate::ollama::DEFAULT_CTX,
            ai_language: "hu".into(),
        }
    }
}

impl Settings {
    /// The key of the chosen provider (for the Claude CLI: its path).
    pub fn ai_key(&self) -> &str {
        match self.ai_provider.as_str() {
            "deepseek" => &self.deepseek_api_key,
            "claude-cli" => &self.claude_cli_path,
            "ollama" => &self.ollama_url,
            _ => &self.anthropic_api_key,
        }
    }

    pub fn ai_model_id(&self) -> &str {
        match self.ai_provider.as_str() {
            "deepseek" => &self.deepseek_model,
            "ollama" => &self.ollama_model,
            _ => &self.ai_model,
        }
    }
}

/// A saved connection. Every protocol uses the fields it needs.
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Site {
    pub id: String,
    pub name: String,
    /// ftp | ftps | ftps-implicit | sftp | s3 | onedrive | gdrive | smb | nextsd | cbm | adf | ultimate | agon | next
    pub protocol: String,
    pub host: String,
    /// 0 = the protocol's default
    pub port: u16,
    pub user: String,
    /// Empty = asked at connect time.
    pub password: String,
    /// SFTP private key file; empty = the default keys in ~/.ssh.
    pub key_path: String,
    pub passphrase: String,
    /// FTP: active mode instead of passive.
    pub active: bool,
    pub remote_dir: String,
    pub local_dir: String,
    /// Tab colour, e.g. "#e05577"; empty = none.
    pub color: String,
    pub folder: String,
    pub notes: String,
    pub s3_region: String,
    /// Custom endpoint for S3-compatible services (R2, MinIO, Wasabi…).
    pub s3_endpoint: String,
    pub s3_bucket: String,
    pub s3_path_style: bool,
    /// Azure application (client) id of this OneDrive connection; empty = the old global one
    pub onedrive_client_id: String,
    pub onedrive_refresh_token: String,
    pub onedrive_account: String,
    /// Google Cloud OAuth client ("Desktop app") of this Google Drive connection
    pub gdrive_client_id: String,
    pub gdrive_client_secret: String,
    pub gdrive_refresh_token: String,
    pub gdrive_account: String,
    /// ZX Spectrum Next SD card image (CSpect, ZEsarUX)
    pub sd_image: String,
    /// Commodore (.d64 / .d71 / .d81) or Amiga (.adf, .hdf, .vhd) disk image
    pub disk_image: String,
    /// Agon: serial port ("/dev/cu.usbserial-…", "COM3"); empty = the only CH340 one
    pub agon_port: String,
    /// Agon: the receiver program typed in console mode ("recv", "ymodem -r")
    pub agon_receiver: String,
    /// Agon: the VDP's console mode is on, so FileStar types the commands itself
    pub agon_console: bool,
    /// Agon: envenomator's ymodem is installed, so `ymodem -s` can send files here (downloads)
    pub agon_ymodem_send: bool,
}

impl Site {
    pub fn port_or_default(&self) -> u16 {
        if self.port != 0 {
            return self.port;
        }
        match self.protocol.as_str() {
            "sftp" => 22,
            "smb" => 445,
            "ftps-implicit" => 990,
            _ => 21,
        }
    }
}

fn load_json<T: DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Writes through a temporary file, so a crash never leaves half a file.
fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub struct Store {
    dir: PathBuf,
    settings: Mutex<Settings>,
    sites: Mutex<Vec<Site>>,
    known_hosts: Mutex<BTreeMap<String, String>>,
}

impl Store {
    pub fn load(dir: PathBuf) -> Self {
        let settings: Settings = load_json(&dir.join("settings.json"));
        apply_timeout(settings.timeout);
        crate::ollama::set_ctx(settings.ollama_ctx);
        Self {
            settings: Mutex::new(settings),
            sites: Mutex::new(load_json(&dir.join("sites.json"))),
            known_hosts: Mutex::new(load_json(&dir.join("known_hosts.json"))),
            dir,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn save_settings(&self, s: Settings) -> Result<(), String> {
        save_json(&self.dir.join("settings.json"), &s)?;
        apply_timeout(s.timeout);
        crate::ollama::set_ctx(s.ollama_ctx);
        *self.settings.lock().unwrap() = s;
        Ok(())
    }

    pub fn sites(&self) -> Vec<Site> {
        self.sites.lock().unwrap().clone()
    }

    pub fn save_sites(&self, sites: Vec<Site>) -> Result<(), String> {
        save_json(&self.dir.join("sites.json"), &sites)?;
        *self.sites.lock().unwrap() = sites;
        Ok(())
    }

    /// Changes one saved site in place (e.g. a renewed OneDrive token).
    pub fn update_site(&self, id: &str, f: impl FnOnce(&mut Site)) -> Result<(), String> {
        let mut sites = self.sites.lock().unwrap();
        if let Some(s) = sites.iter_mut().find(|s| s.id == id) {
            f(s);
            save_json(&self.dir.join("sites.json"), &*sites)?;
        }
        Ok(())
    }

    pub fn known_host(&self, key: &str) -> Option<String> {
        self.known_hosts.lock().unwrap().get(key).cloned()
    }

    pub fn trust_host(&self, key: &str, fingerprint: &str) -> Result<(), String> {
        let mut m = self.known_hosts.lock().unwrap();
        m.insert(key.to_string(), fingerprint.to_string());
        save_json(&self.dir.join("known_hosts.json"), &*m)
    }
}
