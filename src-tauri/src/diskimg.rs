//! Disk images in the local file panes: they open like a folder, so
//! "/c64/games.d64/game.prg" is a file in a Commodore image and
//! "/amiga/wb.adf/Devs/system-configuration" one in an Amiga image. In a hard
//! disk image (.hdf, .vhd) with partitions these are the first level: "x.hdf/DH0/S".
//! `Amiga` is the connection of an Amiga image opened as its own tab.

use crate::conn::WalkItem;
use crate::xfer::{Entry, Progress, CANCELLED};
use crate::{adf, cbm, hdf};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Cbm,
    Adf,
    Hdf,
}

fn kind(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_string_lossy();
    if adf::is_adf(&ext) {
        Some(Kind::Adf)
    } else if ext.eq_ignore_ascii_case("hdf") || ext.eq_ignore_ascii_case("vhd") {
        Some(Kind::Hdf)
    } else {
        cbm::Kind::parse(&ext).map(|_| Kind::Cbm)
    }
}

/// The file name is that of a disk image FileStar can open.
pub fn is_image(path: &str) -> bool {
    kind(Path::new(path)).is_some()
}

/// A disk image, or a file or folder in it.
#[derive(Clone, Debug)]
pub struct Place {
    kind: Kind,
    /// The image file.
    pub img: PathBuf,
    /// "a/b" in the image; empty = the image itself.
    pub inner: String,
}

/// A local path that is a disk image or in one.
pub fn split(path: &str) -> Option<Place> {
    let comps: Vec<_> = Path::new(path).components().collect();
    let mut img = PathBuf::new();
    for (i, c) in comps.iter().enumerate() {
        img.push(c);
        if let Some(kind) = kind(&img).filter(|_| img.is_file()) {
            let rest: Vec<String> = comps[i + 1..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            return Some(Place { kind, img, inner: rest.join("/") });
        }
    }
    None
}

/// A local path in a disk image. None for a plain path or the image itself.
pub fn inside(path: &str) -> Option<Place> {
    split(path).filter(|p| !p.inner.is_empty())
}

impl Place {
    /// The last part of the path in the image.
    pub fn name(&self) -> &str {
        self.inner.rsplit('/').next().unwrap_or("")
    }

    fn flat(&self) -> Result<(), String> {
        if self.inner.is_empty() { Ok(()) } else { Err(cbm::no_folders()) }
    }

    pub fn list(&self) -> Result<Vec<Entry>, String> {
        match self.kind {
            Kind::Cbm => self.flat().and_then(|_| cbm::local_read(&self.img, |i| i.list())),
            Kind::Adf => adf::local_read(&self.img, |v| v.list(&self.inner)),
            Kind::Hdf => hdf::local(&self.img, false, |h| h.list(&self.inner)),
        }
    }

    /// Everything under the folder, folders first.
    pub fn walk(&self) -> Result<Vec<WalkItem>, String> {
        match self.kind {
            Kind::Cbm => Ok(self.list()?.into_iter().map(|e| WalkItem { rel: e.name, dir: false, size: e.size, mtime: None }).collect()),
            Kind::Adf => adf::local_read(&self.img, |v| v.walk(&self.inner)),
            Kind::Hdf => hdf::local(&self.img, false, |h| h.walk(&self.inner)),
        }
    }

    /// (folder?, size, date), None when there is no such entry.
    pub fn stat(&self) -> Option<(bool, u64, Option<i64>)> {
        match self.kind {
            Kind::Cbm => cbm::local_size(&self.img, &self.inner).map(|n| (false, n, None)),
            Kind::Adf => adf::local_read(&self.img, |v| Ok(v.stat(&self.inner))).ok().flatten(),
            Kind::Hdf => hdf::local(&self.img, false, |h| Ok(h.stat(&self.inner))).ok().flatten(),
        }
    }

    /// The contents and the date of a file.
    pub fn read(&self) -> Result<(Vec<u8>, Option<i64>), String> {
        match self.kind {
            Kind::Cbm => cbm::local_read(&self.img, |i| i.read_file(&self.inner)).map(|b| (b, None)),
            Kind::Adf => adf::local_read(&self.img, |v| Ok((v.read_file(&self.inner)?, v.stat(&self.inner).and_then(|s| s.2)))),
            Kind::Hdf => hdf::local(&self.img, false, |h| h.read_file(&self.inner)),
        }
    }

    pub fn write(&self, bytes: &[u8], mtime: Option<i64>) -> Result<(), String> {
        match self.kind {
            Kind::Cbm => cbm::local_change(&self.img, |i| i.write_file(&self.inner, bytes)),
            Kind::Adf => adf::local_change(&self.img, |v| v.write_file(&self.inner, bytes, mtime)),
            Kind::Hdf => hdf::local(&self.img, true, |h| h.write_file(&self.inner, bytes, mtime)),
        }
    }

    pub fn mkdir(&self) -> Result<(), String> {
        match self.kind {
            Kind::Cbm => Err(cbm::no_folders()),
            Kind::Adf => adf::local_change(&self.img, |v| v.mkdir(&self.inner)),
            Kind::Hdf => hdf::local(&self.img, true, |h| h.mkdir(&self.inner)),
        }
    }

    pub fn remove(&self) -> Result<(), String> {
        match self.kind {
            Kind::Cbm => cbm::local_change(&self.img, |i| i.remove(&self.inner)),
            Kind::Adf => adf::local_change(&self.img, |v| v.remove(&self.inner)),
            Kind::Hdf => hdf::local(&self.img, true, |h| h.remove(&self.inner)),
        }
    }

    /// Renames within one image. false: the target is in another partition, so it has to be copied.
    pub fn rename(&self, to: &Place) -> Result<bool, String> {
        match self.kind {
            Kind::Cbm => cbm::local_change(&self.img, |i| i.rename(&self.inner, &to.inner)).map(|_| true),
            _ => self.amiga_rename(to, false),
        }
    }

    fn amiga_rename(&self, to: &Place, replace: bool) -> Result<bool, String> {
        match self.kind {
            Kind::Adf => adf::local_change(&self.img, |v| v.rename(&self.inner, &to.inner, replace)).map(|_| true),
            _ => hdf::local(&self.img, true, |h| h.rename(&self.inner, &to.inner, replace)),
        }
    }

    /// Moves within one Amiga image, over a file already there. false: it has to be copied.
    pub fn move_to(&self, to: &Place) -> Result<bool, String> {
        if self.kind == Kind::Cbm || self.img != to.img { Ok(false) } else { self.amiga_rename(to, true) }
    }

    /// Name, file system and free blocks of an Amiga image (of the partition the path is in).
    pub fn info(&self) -> Result<adf::Info, String> {
        match self.kind {
            Kind::Cbm => Err("not an Amiga disk image".into()),
            Kind::Adf => adf::local_read(&self.img, |v| Ok(v.info())),
            Kind::Hdf => hdf::local(&self.img, false, |h| h.info(&self.inner)),
        }
    }
}

/// An Amiga disk image as a connection.
pub struct Amiga {
    kind: Kind,
    img: PathBuf,
}

impl Amiga {
    pub async fn open(image: &str) -> Result<(Self, String), String> {
        let image = image.trim().trim_matches('"');
        if image.is_empty() {
            return Err("disk image file missing".into());
        }
        let img = PathBuf::from(image);
        if !img.is_file() {
            return Err(format!("disk image not found: {image}"));
        }
        let kind = kind(&img).filter(|k| *k != Kind::Cbm).ok_or("not an .adf, .hdf or .vhd file")?;
        let me = Self { kind, img };
        me.run("", |p| p.info()).await?;
        Ok((me, "/".into()))
    }

    async fn run<T: Send + 'static>(&self, path: &str, f: impl FnOnce(Place) -> Result<T, String> + Send + 'static) -> Result<T, String> {
        let p = self.at(path);
        tokio::task::spawn_blocking(move || f(p)).await.map_err(|e| e.to_string())?
    }

    fn at(&self, path: &str) -> Place {
        Place { kind: self.kind, img: self.img.clone(), inner: path.trim_matches('/').to_string() }
    }

    pub async fn info(&self, path: &str) -> Result<adf::Info, String> {
        self.run(path, |p| p.info()).await
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        self.run(path, |p| p.list()).await
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.run(path, |p| p.mkdir()).await
    }

    pub async fn remove(&self, path: &str) -> Result<(), String> {
        self.run(path, |p| p.remove()).await
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let to = self.at(to);
        if self.run(from, move |p| p.rename(&to)).await? {
            return Ok(());
        }
        Err(crate::settings::tr("Másik partícióra csak másolni lehet.", "Between partitions files can only be copied."))
    }

    pub async fn download(&self, remote: &str, local: &str, p: Progress) -> Result<(), String> {
        p.check()?;
        let to = PathBuf::from(local);
        let n = self.run(remote, move |r| crate::commands::extract_place(&r, &to)).await?;
        p.add(n).or_else(|e| if e == CANCELLED { Ok(()) } else { Err(e) })
    }

    pub async fn upload(&self, local: &str, remote: &str, p: Progress) -> Result<(), String> {
        p.check()?;
        let md = tokio::fs::metadata(local).await.map_err(|e| format!("{local}: {e}"))?;
        // a floppy holds at most 1.76 MB, a file on FFS 2 GB
        if md.len() > if self.kind == Kind::Adf { 4 << 20 } else { (2 << 30) - 1 } {
            return Err(crate::settings::tr("A fájl túl nagy a lemezhez.", "The file is too large for the disk."));
        }
        let from = local.to_string();
        let mtime = crate::commands::mtime(&md);
        let n = self
            .run(remote, move |r| {
                let b = std::fs::read(&from).map_err(|e| format!("{from}: {e}"))?;
                r.write(&b, mtime).map(|_| b.len() as u64)
            })
            .await?;
        p.add(n).or_else(|e| if e == CANCELLED { Ok(()) } else { Err(e) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{copy_tree, local_rename};

    #[test]
    fn copies_between_folders_and_images() {
        let dir = std::env::temp_dir().join(format!("filestar-diskimg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/sub/empty")).unwrap();
        std::fs::write(dir.join("src/a.txt"), b"hello").unwrap();
        std::fs::write(dir.join("src/sub/b.prg"), b"\x01\x08x").unwrap();
        let img = dir.join("Work.ADF");
        adf::create(&img.display().to_string(), "Work", true, false).unwrap();
        let d64 = dir.join("x.d64");
        cbm::create(&d64.display().to_string(), "d64", b"X", b"01").unwrap();

        assert!(inside(&img.display().to_string()).is_none());
        copy_tree(&dir.join("src"), &img.join("src")).unwrap();
        let p = inside(&img.join("SRC").join("sub").display().to_string()).unwrap();
        assert_eq!((p.name(), p.stat().unwrap().0), ("sub", true));
        assert_eq!(p.list().unwrap().len(), 2);
        // image → folder, image → other image, and not into itself
        copy_tree(&img.join("src"), &dir.join("out")).unwrap();
        assert_eq!(std::fs::read(dir.join("out/a.txt")).unwrap(), b"hello");
        assert!(dir.join("out/sub/empty").is_dir());
        copy_tree(&img.join("src/sub/b.prg"), &d64.join("b.prg")).unwrap();
        assert_eq!(inside(&d64.join("b.prg").display().to_string()).unwrap().read().unwrap().0, b"\x01\x08x");
        assert!(copy_tree(&img.join("src"), &d64.join("src")).is_err());
        assert!(copy_tree(&img.join("src"), &img.join("src/sub/src")).is_err());
        assert!(copy_tree(&img.join("src"), &img.join("copy")).is_ok());
        // rename in the image; moving out of it copies and deletes
        let s = |p: PathBuf| p.display().to_string();
        local_rename(s(img.join("copy")), s(img.join("moved"))).unwrap();
        local_rename(s(img.join("moved")), s(dir.join("moved"))).unwrap();
        assert!(dir.join("moved/sub/b.prg").is_file());
        assert!(inside(&s(img.join("moved"))).unwrap().stat().is_none());
        // a hard disk image: into a partition, from there to the floppy, and back out
        let h = dir.join("hd.hdf");
        hdf::create(&s(h.clone()), "System", 8).unwrap();
        copy_tree(&dir.join("src"), &h.join("DH0/src")).unwrap();
        copy_tree(&h.join("DH0/src"), &img.join("from-hd")).unwrap();
        local_rename(s(h.join("DH0/src")), s(h.join("dh0/renamed"))).unwrap();
        local_rename(s(h.join("DH0/renamed")), s(dir.join("hd-out"))).unwrap();
        assert_eq!(std::fs::read(dir.join("hd-out/a.txt")).unwrap(), b"hello");
        assert!(inside(&s(img.join("from-hd/sub/empty"))).unwrap().stat().unwrap().0);
        assert!(split(&s(h.join("DH0"))).unwrap().list().unwrap().is_empty());
        assert!(copy_tree(&dir.join("src"), &h.join("src")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same images as a connection of their own.
    #[tokio::test]
    async fn as_a_connection() {
        let dir = std::env::temp_dir().join(format!("filestar-amigaconn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = |n: &str| dir.join(n).display().to_string();
        adf::create(&s("a.adf"), "Work", true, false).unwrap();
        hdf::create(&s("h.hdf"), "System", 8).unwrap();
        std::fs::write(s("src"), b"hello").unwrap();
        let p = || Progress::new(None, String::new(), 5, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
        for (img, root) in [("a.adf", ""), ("h.hdf", "/DH0")] {
            let (c, home) = Amiga::open(&s(img)).await.unwrap();
            assert_eq!(home, "/");
            c.mkdir(&format!("{root}/S")).await.unwrap();
            c.upload(&s("src"), &format!("{root}/S/x"), p()).await.unwrap();
            c.rename(&format!("{root}/S/x"), &format!("{root}/y")).await.unwrap();
            c.download(&format!("{root}/y"), &s("out"), p()).await.unwrap();
            assert_eq!(std::fs::read(s("out")).unwrap(), b"hello");
            c.remove(&format!("{root}/S")).await.unwrap();
            assert_eq!(c.list(&format!("{root}/")).await.unwrap().len(), 1);
            assert!(c.info(root).await.unwrap().free > 0);
        }
        assert!(Amiga::open(&s("src")).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
