//! Windows file sharing (SMB 2 / 3, Samba) through the pure-Rust `smb` crate.
//!
//! Paths are "/share/folder/file": the root lists the server's disk shares,
//! and a share is connected the first time a path inside it is used.

use crate::settings::Site;
use crate::srvsvc;
use crate::xfer::{cancel_aware, sort_entries, Entry, Progress};
use futures_util::StreamExt;
use smb::{
    Client, ClientConfig, ConnectionConfig, CreateOptions, Directory, FileAccessMask, FileAttributes, FileCreateArgs, FileDispositionInformation,
    FileFullDirectoryInformation, FileRenameInformation, GetLen, IoctlBuffer, PipeTransceiveRequest, Resource, ResourceHandle, UncPath,
};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

/// Largest block of one read or write request, within what the server allows.
const BLOCK: u32 = 1024 * 1024;
/// Seconds between the Windows (1601) and the Unix (1970) epoch.
const EPOCH_DIFF: i64 = 11_644_473_600;

pub struct Smb {
    client: Client,
    /// "host" or "host:port", as the UNC paths name it
    server: String,
    user: String,
    password: String,
    /// shares already connected (lower case)
    shares: Mutex<HashSet<String>>,
    block: usize,
}

/// Readable text for an SMB error; a wrong user or password is AUTH_FAILED.
fn err(e: impl ToString) -> String {
    let s = e.to_string();
    // the crate names some statuses and gives others only as a number
    let has = |name: &str, code: &str| s.contains(name) || s.to_lowercase().contains(code);
    if has("Logon Failure", "0xc000006d") {
        return "AUTH_FAILED".into();
    }
    let hint = if has("Bad Network Name", "0xc00000cc") {
        " (no share of this name on the server)"
    } else if has("Access Denied", "0xc0000022") {
        " (the user has no access to it)"
    } else if has("Account Restriction", "0xc000006e") || has("Account Disabled", "0xc0000072") {
        " (the server refused this login: a guest login is often disabled, enter a user name and password; on a Mac the user name is the account's short name)"
    } else {
        ""
    };
    format!("SMB: {s}{hint}")
}

/// A failed first connection: says when the server did not answer at all.
fn reach_err(e: smb::Error, host: &str, port: u16) -> String {
    let s = e.to_string();
    if s.contains("Timed out") || s.contains("refused") || s.contains("unreachable") || s.contains("IO Error") {
        return format!("SMB: no answer from {host}, port {port} ({s}). Is file sharing (SMB) on, and does the firewall let it through?");
    }
    err(s)
}

/// What the Server field holds: "nas", "nas:445", "smb://nas/Public/a" or "\\nas\Public"
/// → ("nas", "/Public/a").
fn host_and_path(field: &str) -> (String, String) {
    let f = field.trim();
    let f = f.strip_prefix("smb://").or_else(|| f.strip_prefix("SMB://")).unwrap_or(f);
    let f = f.replace('\\', "/");
    let f = f.trim_start_matches('/');
    match f.split_once('/') {
        Some((h, rest)) => (h.to_string(), norm_dir(rest)),
        None => (f.to_string(), String::new()),
    }
}

fn norm_dir(p: &str) -> String {
    let p = p.trim_matches('/');
    if p.is_empty() {
        String::new()
    } else {
        format!("/{p}")
    }
}

/// The address to connect to: an IPv4 one if the name has any (a ".local" name
/// often gives an IPv6 link-local address first, which cannot be reached without
/// its interface), else a routable IPv6 one.
async fn resolve(host: &str, port: u16) -> Result<String, String> {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(host.to_string());
    }
    let addrs: Vec<std::net::SocketAddr> = match tokio::time::timeout(crate::settings::net_timeout(), tokio::net::lookup_host((host, port))).await {
        Ok(Ok(a)) => a.collect(),
        _ => return Err(format!("SMB: cannot find the server \"{host}\". Check the name, or enter its IP address (a Windows network name without DNS is not found).")),
    };
    let v4 = addrs.iter().find(|a| a.is_ipv4());
    let v6 = addrs.iter().find(|a| matches!(a.ip(), std::net::IpAddr::V6(ip) if (ip.segments()[0] & 0xffc0) != 0xfe80));
    match v4.or(v6) {
        Some(std::net::SocketAddr::V4(a)) => Ok(a.ip().to_string()),
        Some(std::net::SocketAddr::V6(a)) => Ok(format!("[{}]", a.ip())),
        None => Err(format!("SMB: the server \"{host}\" has no reachable address")),
    }
}

/// "/share/a/b" → ("share", "a\b"); the root gives ("", "").
fn parts(path: &str) -> (String, String) {
    let p = path.trim_matches('/');
    match p.split_once('/') {
        Some((share, rest)) => (share.to_string(), rest.trim_matches('/').replace('/', "\\")),
        None => (p.to_string(), String::new()),
    }
}

/// The open handle behind any kind of resource.
fn handle(r: &Resource) -> &ResourceHandle {
    match r {
        Resource::File(f) => f,
        Resource::Directory(d) => d,
        Resource::Pipe(p) => p,
    }
}

fn unix_time(ft: u64) -> Option<i64> {
    (ft != 0).then(|| (ft / 10_000_000) as i64 - EPOCH_DIFF)
}

impl Smb {
    pub async fn open(site: &Site, password: &str) -> Result<(Self, String), String> {
        let (mut host, in_field) = host_and_path(&site.host);
        // "host:port" in the Server field
        let mut port = site.port;
        if let Some((h, p)) = host.rsplit_once(':') {
            if !h.contains(':') {
                if let Ok(p) = p.parse() {
                    port = p;
                    host = h.to_string();
                }
            }
        }
        if host.is_empty() {
            return Err("SMB: server name missing".into());
        }
        let port = if port == 0 { 445 } else { port };
        let server = resolve(&host, port).await?;
        let connection = ConnectionConfig {
            port: Some(port),
            timeout: Some(crate::settings::net_timeout()),
            // Samba / NAS guest shares are often unsigned
            // straight to SMB 2: the SMB 1 style opening is answered differently by
            // macOS (credits other than 1), which the crate refuses
            smb2_only_negotiate: true,
            allow_unsigned_guest_access: site.user.trim().is_empty() || site.user.trim().eq_ignore_ascii_case("guest"),
            ..Default::default()
        };
        let client = Client::new(ClientConfig { connection, ..Default::default() });
        let user = if site.user.trim().is_empty() { "Guest".to_string() } else { site.user.trim().to_string() };
        let me = Self { client, server, user, password: password.to_string(), shares: Mutex::new(HashSet::new()), block: BLOCK as usize };

        // a start folder names the share to begin with; else the server's share list
        let start = if site.remote_dir.trim().is_empty() { in_field.as_str() } else { site.remote_dir.trim() };
        let (share, _) = parts(start);
        let home = if share.is_empty() {
            me.client.ipc_connect(&me.server, &me.user, me.password.clone()).await.map_err(|e| reach_err(e, &host, port))?;
            me.shares.lock().await.insert("ipc$".into());
            "/".to_string()
        } else {
            let unc = UncPath::new(&me.server).map_err(err)?.with_share(&share).map_err(err)?;
            me.client.share_connect(&unc, &me.user, me.password.clone()).await.map_err(|e| reach_err(e, &host, port))?;
            me.shares.lock().await.insert(share.to_lowercase());
            format!("/{}", start.trim_matches('/'))
        };
        let mut me = me;
        if let Ok(conn) = me.client.get_connection(&me.server).await {
            if let Some(info) = conn.conn_info() {
                let n = info.negotiation.max_read_size.min(info.negotiation.max_write_size).min(BLOCK);
                me.block = n.max(64 * 1024) as usize;
            }
        }
        Ok((me, home))
    }

    /// Connects the share once and gives its UNC path.
    async fn tree(&self, share: &str) -> Result<UncPath, String> {
        let unc = UncPath::new(&self.server).map_err(err)?.with_share(share).map_err(err)?;
        let mut shares = self.shares.lock().await;
        if !shares.contains(&share.to_lowercase()) {
            self.client.share_connect(&unc, &self.user, self.password.clone()).await.map_err(err)?;
            shares.insert(share.to_lowercase());
        }
        Ok(unc)
    }

    /// The UNC path of a file or folder inside a share.
    async fn unc(&self, path: &str) -> Result<UncPath, String> {
        let (share, rest) = parts(path);
        if share.is_empty() {
            return Err("SMB: choose a share first".into());
        }
        let unc = self.tree(&share).await?;
        Ok(if rest.is_empty() { unc } else { unc.with_path(&rest) })
    }

    /// The server's folder shares: NetrShareEnum with classic NDR, which every
    /// server speaks; the crate's own (NDR64 only) as a second try.
    async fn list_shares(&self) -> Result<Vec<Entry>, String> {
        {
            let mut shares = self.shares.lock().await;
            if !shares.contains("ipc$") {
                self.client.ipc_connect(&self.server, &self.user, self.password.clone()).await.map_err(err)?;
                shares.insert("ipc$".into());
            }
        }
        let first = match self.share_enum_ndr().await {
            Ok(list) => {
                let mut out: Vec<Entry> = list
                    .into_iter()
                    .filter(|s| s.is_disk() && !s.name.is_empty())
                    .map(|s| Entry { name: s.name, dir: true, size: 0, mtime: None, perms: None, link: false })
                    .collect();
                sort_entries(&mut out);
                return Ok(out);
            }
            Err(e) => e,
        };
        let shares = self.client.list_shares(&self.server).await.map_err(|e| {
            format!("SMB: the server does not list its shares ({first}; {e}). Type the share in the path bar, e.g. /Public, or set it as the remote start folder.")
        })?;
        let mut out = vec![];
        for s in shares {
            let kind = &*s.share_type;
            if kind.kind() != smb_rpc::interface::ShareKind::Disk || kind.special() {
                continue;
            }
            let Some(name) = s.netname.as_ref().map(|n| n.to_string()) else { continue };
            let name = name.trim_end_matches('\0').to_string();
            if name.is_empty() || name.ends_with('$') {
                continue;
            }
            out.push(Entry { name, dir: true, size: 0, mtime: None, perms: None, link: false });
        }
        sort_entries(&mut out);
        Ok(out)
    }

    async fn share_enum_ndr(&self) -> Result<Vec<srvsvc::Share>, String> {
        let pipe = self.client.open_pipe(&self.server, "srvsvc").await.map_err(err)?;
        let call = |req: Vec<u8>| {
            let pipe = &pipe;
            async move {
                let r = pipe.fsctl_with_options(PipeTransceiveRequest::from(IoctlBuffer::from(req)), 65_536).await.map_err(err)?;
                let bytes: &[u8] = r.as_ref();
                Ok::<Vec<u8>, String>(bytes.to_vec())
            }
        };
        let res: Result<Vec<srvsvc::Share>, String> = async {
            srvsvc::check_bind_ack(&call(srvsvc::bind()).await?)?;
            let host = self.server.trim_start_matches('[').trim_end_matches(']');
            srvsvc::parse_share_enum(&call(srvsvc::share_enum(host)).await?)
        }
        .await;
        let _ = pipe.close().await;
        res
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        if parts(path).0.is_empty() {
            return self.list_shares().await;
        }
        let dir = match self.client.create_file(&self.unc(path).await?, &FileCreateArgs::make_list_dir()).await.map_err(err)? {
            Resource::Directory(d) => Arc::new(d),
            r => {
                let _ = handle(&r).close().await;
                return Err(format!("SMB: {path} is not a folder"));
            }
        };
        let mut out = vec![];
        let res: Result<(), String> = async {
            let mut stream = Directory::query::<FileFullDirectoryInformation>(&dir, "*").await.map_err(err)?;
            while let Some(it) = stream.next().await {
                let it = it.map_err(err)?;
                let name = it.file_name.to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let is_dir = it.file_attributes.directory();
                out.push(Entry {
                    name,
                    dir: is_dir,
                    size: if is_dir { 0 } else { it.end_of_file },
                    mtime: unix_time(*it.last_write_time),
                    perms: None,
                    link: it.file_attributes.reparse_point(),
                });
            }
            Ok(())
        }
        .await;
        let _ = dir.close().await;
        res?;
        sort_entries(&mut out);
        Ok(out)
    }

    /// Shares are the server's: they cannot be made, deleted or renamed here.
    fn not_a_share(path: &str) -> Result<(), String> {
        if parts(path).1.is_empty() {
            return Err("SMB: this is the list of the server's shares; open a share first, then make folders inside it".into());
        }
        Ok(())
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        Self::not_a_share(path)?;
        let args = FileCreateArgs::make_create_new(FileAttributes::new().with_directory(true), CreateOptions::new().with_directory_file(true));
        let r = self.client.create_file(&self.unc(path).await?, &args).await.map_err(err)?;
        handle(&r).close().await.map_err(err)
    }

    async fn delete(&self, path: &str, dir: bool) -> Result<(), String> {
        Self::not_a_share(path)?;
        let mut args = FileCreateArgs::make_open_existing(FileAccessMask::new().with_generic_read(true).with_delete(true));
        if dir {
            args = args.with_options(CreateOptions::new().with_directory_file(true));
        }
        let r = self.client.create_file(&self.unc(path).await?, &args).await.map_err(err)?;
        let res = handle(&r).set_info(FileDispositionInformation { delete_pending: true.into() }).await.map_err(err);
        let closed = handle(&r).close().await.map_err(err);
        res.and(closed)
    }

    pub async fn remove_file(&self, path: &str) -> Result<(), String> {
        self.delete(path, false).await
    }

    /// Deletes an empty folder.
    pub async fn remove_dir(&self, path: &str) -> Result<(), String> {
        self.delete(path, true).await
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        Self::not_a_share(from)?;
        let ((s1, _), (s2, rest)) = (parts(from), parts(to));
        if !s1.eq_ignore_ascii_case(&s2) || rest.is_empty() {
            return Err("SMB: a file can only be moved within its share".into());
        }
        let args = FileCreateArgs::make_open_existing(FileAccessMask::new().with_generic_read(true).with_delete(true));
        let r = self.client.create_file(&self.unc(from).await?, &args).await.map_err(err)?;
        let res = handle(&r).set_info(FileRenameInformation { replace_if_exists: false.into(), root_directory: 0, file_name: rest.into() }).await.map_err(err);
        let closed = handle(&r).close().await.map_err(err);
        res.and(closed)
    }

    pub async fn download(&self, remote: &str, local: &str, p: Progress) -> Result<(), String> {
        let args = FileCreateArgs::make_open_existing(FileAccessMask::new().with_generic_read(true));
        let file = match self.client.create_file(&self.unc(remote).await?, &args).await.map_err(err)? {
            Resource::File(f) => f,
            r => {
                let _ = handle(&r).close().await;
                return Err(format!("SMB: {remote} is not a file"));
            }
        };
        let res: Result<(), String> = async {
            let total = file.get_len().await.map_err(err)?;
            p.set_total(total);
            let mut out = tokio::io::BufWriter::with_capacity(256 * 1024, tokio::fs::File::create(local).await.map_err(|e| format!("{local}: {e}"))?);
            let mut buf = vec![0u8; self.block];
            let mut pos = 0u64;
            let copied: Result<(), String> = async {
                while pos < total {
                    p.check()?;
                    let n = file.read_block(&mut buf, pos, None, false).await.map_err(|e| cancel_aware(&p, err(e)))?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n]).await.map_err(|e| e.to_string())?;
                    pos += n as u64;
                    p.add(n as u64)?;
                }
                out.flush().await.map_err(|e| e.to_string())
            }
            .await;
            if copied.is_err() {
                drop(out);
                let _ = tokio::fs::remove_file(local).await;
            }
            copied
        }
        .await;
        let _ = file.close().await;
        res
    }

    pub async fn upload(&self, local: &str, remote: &str, p: Progress) -> Result<(), String> {
        let mut src = tokio::fs::File::open(local).await.map_err(|e| format!("{local}: {e}"))?;
        let args = FileCreateArgs::make_overwrite(FileAttributes::new().with_archive(true), CreateOptions::new());
        let file = match self.client.create_file(&self.unc(remote).await?, &args).await.map_err(err)? {
            Resource::File(f) => f,
            r => {
                let _ = handle(&r).close().await;
                return Err(format!("SMB: {remote} is not a file"));
            }
        };
        let mut buf = vec![0u8; self.block];
        let mut pos = 0u64;
        let res: Result<(), String> = async {
            loop {
                p.check()?;
                let mut n = 0;
                while n < buf.len() {
                    let k = src.read(&mut buf[n..]).await.map_err(|e| e.to_string())?;
                    if k == 0 {
                        break;
                    }
                    n += k;
                }
                if n == 0 {
                    break;
                }
                let mut sent = 0;
                while sent < n {
                    let k = file.write_block(&buf[sent..n], pos, None).await.map_err(|e| cancel_aware(&p, err(e)))?;
                    if k == 0 {
                        return Err("SMB: the server accepted no data".into());
                    }
                    sent += k;
                    pos += k as u64;
                }
                p.add(n as u64)?;
            }
            Ok(())
        }
        .await;
        let closed = file.close().await.map_err(err);
        res.and(closed)
    }

    pub async fn close(&self) {
        let _ = self.client.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_share_and_path() {
        assert_eq!(parts("/"), ("".into(), "".into()));
        assert_eq!(parts("/Public"), ("Public".into(), "".into()));
        assert_eq!(parts("/Public/a/b.txt"), ("Public".into(), "a\\b.txt".into()));
        assert_eq!(parts("Public/a/"), ("Public".into(), "a".into()));
    }

    #[test]
    fn reads_the_server_field() {
        assert_eq!(host_and_path("nas"), ("nas".into(), "".into()));
        assert_eq!(host_and_path(" smb://nas.local/Public/a/ "), ("nas.local".into(), "/Public/a".into()));
        assert_eq!(host_and_path("\\\\nas\\Public"), ("nas".into(), "/Public".into()));
        assert_eq!(host_and_path("10.0.0.5:1445"), ("10.0.0.5:1445".into(), "".into()));
    }

    #[test]
    fn explains_errors() {
        assert_eq!(err("Unexpected message status: 0xc000006d."), "AUTH_FAILED");
        assert!(err("Unexpected message status: 0xc000006e.").contains("guest login"));
    }

    #[test]
    fn converts_file_time() {
        assert_eq!(unix_time(0), None);
        assert_eq!(unix_time(116_444_736_000_000_000), Some(0));
    }
}
