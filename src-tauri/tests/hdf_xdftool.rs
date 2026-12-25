//! Amiga hard disk images checked against another implementation, amitools:
//! XDFTOOL="python -m amitools.tools.xdftool" cargo test --test hdf_xdftool -- --ignored
use filestar_lib::hdf::{create, local};
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(tool: &str, img: &Path, args: &[&str]) -> String {
    let all = std::env::var("XDFTOOL").expect("XDFTOOL").replace("xdftool", tool);
    let mut words = all.split_whitespace();
    let o = Command::new(words.next().unwrap()).args(words).arg(img).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{tool} {args:?}: {text}");
    text
}

fn data() -> Vec<u8> {
    (0..1_500_000u32).map(|i| (i * 7 + i / 251) as u8).collect()
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("filestar-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Changes `root` (a partition, or "" for a hardfile) and lets xdftool read, check and change it; `sel` selects it there.
fn both(dir: &Path, img: &Path, root: &str, sel: &[&str]) {
    let data = data();
    let (src, out) = (dir.join("src.bin"), dir.join("out.bin"));
    std::fs::write(&src, &data).unwrap();
    let at = |s: &str| format!("{root}{s}");
    local(img, true, |h| {
        h.mkdir(&at("Devs/Keymaps"))?;
        for i in 0..100 {
            h.write_file(&at(&format!("Devs/f{i}")), &data[..i * 700], None)?;
        }
        h.write_file(&at("big"), &data[..900], None)?;
        h.write_file(&at("big"), &data, None)?;
        h.write_file(&at("Devs/f50"), b"short", None)?;
        h.remove(&at("Devs/f7"))?;
        h.rename(&at("Devs/f8"), &at("Devs/Keymaps/moved"), false).map(|_| ())
    })
    .unwrap();
    let xdf = |args: &[&str]| run("xdftool", img, &[sel, args].concat());
    let v = xdf(&["list", "+", "read", "big", out.to_str().unwrap(), "+", "write", src.to_str().unwrap(), "Devs/theirs", "+", "delete", "Devs/f9"]);
    assert!(v.contains("moved") && !v.contains("f7 "), "{v}");
    assert_eq!(std::fs::read(&out).unwrap(), data);
    let free = local(img, true, |h| {
        assert_eq!(h.read_file(&at("Devs/theirs"))?.0, data);
        assert_eq!(h.read_file(&at("Devs/f50"))?.0, b"short");
        assert!(h.read_file(&at("Devs/f9")).is_err());
        h.write_file(&at("last"), &data, None)?;
        Ok(h.info(root)?.free)
    })
    .unwrap();
    let info = xdf(&["info"]);
    assert!(info.contains(&free.to_string()), "{free}: {info}");
}

/// xdfscan checks every block and compares the bitmap with what is in use.
fn scan(img: &Path) {
    let out = run("xdfscan", img, &["-v"]);
    println!("{out}");
    assert!(out.contains("ok") && !out.contains("NOK") && !out.contains("ERROR") && !out.contains("WARN"), "{out}");
}

#[test]
#[ignore]
fn our_partitioned_image() {
    let d = dir("hdf-ours");
    let img = d.join("ours.hdf");
    create(&img.display().to_string(), "System", 20).unwrap();
    let info = run("rdbtool", &img, &["info"]);
    assert!(info.contains("DH0"), "{info}");
    both(&d, &img, "DH0/", &["open", "part=DH0", "+"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
#[ignore]
fn their_partitioned_image() {
    let d = dir("hdf-theirs");
    let img = d.join("theirs.hdf");
    run("rdbtool", &img, &["create", "size=60Mi", "+", "init", "+", "add", "size=20MiB", "name=DH0", "dostype=ofs", "+", "add", "size=20MiB", "name=WORK", "dostype=ffs+intl", "+", "add", "size=15MiB", "name=BIG", "dostype=ffs+intl", "bs=1024"]);
    for (p, dos) in [("DH0", "ofs"), ("WORK", "ffs+intl"), ("BIG", "ffs+intl")] {
        run("xdftool", &img, &["open", &format!("part={p}"), "+", "format", p, dos]);
    }
    for p in ["DH0", "WORK", "BIG"] {
        both(&d, &img, &format!("{p}/"), &["open", &format!("part={p}"), "+"]);
        assert_eq!(local(&img, false, |h| h.info(p)).unwrap().name, p);
    }
    assert_eq!(local(&img, false, |h| h.list("")).unwrap().len(), 3);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
#[ignore]
fn their_hardfile() {
    let d = dir("hdf-hard");
    for dos in ["ofs", "ffs", "ffs+intl", "ffs+dircache"] {
        let img = d.join("hard.hdf");
        let _ = std::fs::remove_file(&img);
        run("xdftool", &img, &["create", "size=20Mi", "+", "format", "Hard", dos]);
        both(&d, &img, "", &[]);
        scan(&img);
    }
    let _ = std::fs::remove_dir_all(&d);
}
