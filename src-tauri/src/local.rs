//! The local file system as a "connection", so that the right-hand pane can
//! show local files as well (two local panes in one tab).
//!
//! The pane works with "/"-separated paths. On Unix they are the real paths;
//! on Windows "/" is the list of drives and "/C:/Users" is C:\Users.

use crate::settings::Store;
use crate::xfer::{sort_entries, Entry, Progress, ProgressReader, CANCELLED};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Local {
    store: Arc<Store>,
}

/// Pane path → real path. `None` for the drive list (Windows "/").
pub fn native(path: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let p = path.replace('\\', "/");
        let p = p.trim_start_matches('/');
        if p.is_empty() {
            return None;
        }
        let mut s = p.replace('/', "\\");
        if s.len() == 2 && s.ends_with(':') {
            s.push('\\');
        }
        Some(PathBuf::from(s))
    }
    #[cfg(not(windows))]
    {
        Some(PathBuf::from(if path.is_empty() { "/" } else { path }))
    }
}

/// Real path → pane path.
pub fn pane_path(path: &str) -> String {
    #[cfg(windows)]
    {
        let p = path.replace('\\', "/");
        let p = p.trim_end_matches('/');
        if p.is_empty() {
            return "/".into();
        }
        if p.starts_with('/') { p.to_string() } else { format!("/{p}") }
    }
    #[cfg(not(windows))]
    {
        path.to_string()
    }
}

fn need(path: &str) -> Result<PathBuf, String> {
    native(path).ok_or_else(|| "not a folder".to_string())
}

fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> impl std::future::Future<Output = Result<T, String>> {
    async move { tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())? }
}

impl Local {
    pub fn open(store: Arc<Store>, home: &str) -> (Self, String) {
        (Self { store }, pane_path(home))
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        let Some(dir) = native(path) else {
            #[cfg(windows)]
            {
                let drives = (b'A'..=b'Z').map(|c| format!("{}:", c as char)).filter(|d| std::path::Path::new(&format!("{d}\\")).exists());
                return Ok(drives.map(|name| Entry { name, dir: true, size: 0, mtime: None, perms: None, link: false }).collect());
            }
            #[cfg(not(windows))]
            unreachable!()
        };
        let show_hidden = self.store.settings().show_hidden;
        blocking(move || {
            // an archive or a Commodore disk image is opened like a folder
            if let Some((arch, inner)) = crate::archive::split(&dir.to_string_lossy()) {
                return crate::archive::list(&arch, &inner);
            }
            if let Some(img) = crate::cbm::image_root(&dir.to_string_lossy()) {
                return crate::cbm::local_read(&img, |i| i.list());
            }
            let mut out = vec![];
            for e in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
                let Ok(e) = e else { continue };
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(lmd) = e.metadata() else { continue };
                let link = e.file_type().map(|t| t.is_symlink()).unwrap_or(false);
                let md = if link { std::fs::metadata(e.path()).unwrap_or(lmd) } else { lmd };
                if !show_hidden && crate::commands::hidden(&name, &md) {
                    continue;
                }
                #[cfg(unix)]
                let perms = {
                    use std::os::unix::fs::PermissionsExt;
                    Some(crate::xfer::mode_string(md.permissions().mode()))
                };
                #[cfg(not(unix))]
                let perms = None;
                out.push(Entry { name, dir: md.is_dir(), size: if md.is_dir() { 0 } else { md.len() }, mtime: crate::commands::mtime(&md), perms, link });
            }
            sort_entries(&mut out);
            Ok(out)
        })
        .await
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        let p = need(path)?;
        if crate::archive::inside(&p.to_string_lossy()) {
            return Err(crate::archive::read_only());
        }
        if crate::cbm::split_local(&p.to_string_lossy()).is_some() {
            return Err(crate::cbm::no_folders());
        }
        blocking(move || std::fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))).await
    }

    pub async fn remove(&self, path: &str) -> Result<(), String> {
        let p = need(path)?;
        blocking(move || {
            if crate::archive::split(&p.to_string_lossy()).is_some_and(|(_, i)| !i.is_empty()) {
                return Err(crate::archive::read_only());
            }
            if let Some((img, name)) = crate::cbm::in_image(&p.to_string_lossy()) {
                return crate::cbm::local_change(&img, |i| i.remove(&name));
            }
            let md = std::fs::symlink_metadata(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            if md.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) }.map_err(|e| format!("{}: {e}", p.display()))
        })
        .await
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let (a, b) = (need(from)?, need(to)?);
        blocking(move || crate::commands::local_rename(a.to_string_lossy().into_owned(), b.to_string_lossy().into_owned())).await
    }

    /// Copies one file with progress; a half-copied file is deleted.
    async fn copy(from: PathBuf, to: PathBuf, p: Progress) -> Result<(), String> {
        p.check()?;
        if let (Ok(a), Ok(b)) = (std::fs::canonicalize(&from), std::fs::canonicalize(&to)) {
            if a == b {
                return Err(format!("{}: the source and the target are the same file", from.display()));
            }
        }
        let src = tokio::fs::File::open(&from).await.map_err(|e| format!("{}: {e}", from.display()))?;
        let mtime = src.metadata().await.ok().and_then(|m| m.modified().ok());
        let mut dst = tokio::fs::File::create(&to).await.map_err(|e| format!("{}: {e}", to.display()))?;
        let mut rd = ProgressReader { inner: src, progress: p.clone() };
        let r = tokio::io::copy(&mut rd, &mut dst).await;
        drop(dst);
        if let Err(e) = r {
            let _ = tokio::fs::remove_file(&to).await;
            return Err(if p.cancelled() { CANCELLED.into() } else { format!("{}: {e}", to.display()) });
        }
        // keep the date, like the other side's copy does
        if let Some(t) = mtime {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&to) {
                let _ = f.set_modified(t);
            }
        }
        Ok(())
    }

    pub async fn download(&self, remote: &str, local: &str, p: Progress) -> Result<(), String> {
        let src = need(remote)?;
        if let Some((arch, inner)) = crate::archive::split(&src.to_string_lossy()).filter(|(_, i)| !i.is_empty()) {
            p.check()?;
            let to = PathBuf::from(local);
            let n = blocking(move || crate::archive::extract(&arch, &inner, &to).map(|_| std::fs::metadata(&to).map(|m| m.len()).unwrap_or(0))).await?;
            return p.add(n).or_else(|e| if e == CANCELLED { Ok(()) } else { Err(e) });
        }
        if let Some((img, name)) = crate::cbm::in_image(&src.to_string_lossy()) {
            p.check()?;
            let b = blocking(move || crate::cbm::local_read(&img, |i| i.read_file(&name))).await?;
            tokio::fs::write(local, &b).await.map_err(|e| format!("{local}: {e}"))?;
            return p.add(b.len() as u64).or_else(|e| if e == CANCELLED { Ok(()) } else { Err(e) });
        }
        Self::copy(src, PathBuf::from(local), p).await
    }

    pub async fn upload(&self, local: &str, remote: &str, p: Progress) -> Result<(), String> {
        let dst = need(remote)?;
        if crate::archive::inside(&dst.to_string_lossy()) {
            return Err(crate::archive::read_only());
        }
        if let Some((img, name)) = crate::cbm::in_image(&dst.to_string_lossy()) {
            p.check()?;
            let b = tokio::fs::read(local).await.map_err(|e| format!("{local}: {e}"))?;
            let n = b.len() as u64;
            blocking(move || crate::cbm::local_change(&img, |i| i.write_file(&name, &b))).await?;
            return p.add(n).or_else(|e| if e == CANCELLED { Ok(()) } else { Err(e) });
        }
        Self::copy(PathBuf::from(local), dst, p).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn paths() {
        assert_eq!(native("/a/b"), Some(PathBuf::from("/a/b")));
        assert_eq!(pane_path("/home/x"), "/home/x");
    }

    #[tokio::test]
    async fn copy_keeps_data() {
        use std::sync::atomic::AtomicBool;
        let dir = std::env::temp_dir().join(format!("ftpstar-local-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        std::fs::write(&a, b"hello").unwrap();
        let p = || Progress::new(None, String::new(), 5, Arc::new(AtomicBool::new(false)));
        Local::copy(a.clone(), b.clone(), p()).await.unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"hello");
        assert!(Local::copy(a.clone(), a.clone(), p()).await.is_err());
        assert_eq!(std::fs::read(&a).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn paths() {
        assert_eq!(native("/"), None);
        assert_eq!(native("/C:"), Some(PathBuf::from("C:\\")));
        assert_eq!(native("/C:/Users/x"), Some(PathBuf::from("C:\\Users\\x")));
        assert_eq!(pane_path("C:\\Users\\x"), "/C:/Users/x");
        assert_eq!(pane_path("C:\\"), "/C:");
    }
}
