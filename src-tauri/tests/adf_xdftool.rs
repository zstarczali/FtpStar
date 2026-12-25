//! Amiga images checked against another implementation, amitools' xdftool:
//! XDFTOOL="python -m amitools.tools.xdftool" cargo test --test adf_xdftool -- --ignored
use filestar_lib::adf::{create, local_change, local_read};
use std::path::Path;
use std::process::Command;

fn xdf(img: &Path, args: &[&str]) -> String {
    run(&std::env::var("XDFTOOL").expect("XDFTOOL"), img, args)
}

/// xdfscan checks every block and compares the bitmap with what is in use.
fn scan(img: &Path) {
    let out = run(&std::env::var("XDFTOOL").unwrap().replace("xdftool", "xdfscan"), img, &["-v"]);
    println!("{out}");
    assert!(out.contains("ok") && !out.contains("NOK") && !out.contains("ERROR") && !out.contains("WARN"), "{out}");
}

fn run(tool: &str, img: &Path, args: &[&str]) -> String {
    let mut words = tool.split_whitespace();
    let o = Command::new(words.next().unwrap()).args(words).arg(img).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "xdftool {args:?}: {text}");
    text
}

#[test]
#[ignore]
fn both_ways() {
    let dir = std::env::temp_dir().join(format!("filestar-xdf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let data: Vec<u8> = (0..150_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
    let (src, out) = (dir.join("src.bin"), dir.join("out.bin"));
    std::fs::write(&src, &data).unwrap();
    for ffs in [false, true] {
        // ours, read and checked by xdftool, then changed by it
        let img = dir.join(format!("ours-{ffs}.adf"));
        create(&img.display().to_string(), "Work", ffs, false).unwrap();
        local_change(&img, |v| {
            v.mkdir("Devs/Keymaps")?;
            for i in 0..100 {
                v.write_file(&format!("Devs/f{i}"), &data[..i * 50], None)?;
            }
            v.write_file("big", &data, None)?;
            v.remove("Devs/f7")?;
            v.rename("Devs/f8", "Devs/Keymaps/moved", false)
        })
        .unwrap();
        scan(&img);
        let v = xdf(&img, &["list", "+", "read", "big", out.to_str().unwrap(), "+", "write", src.to_str().unwrap(), "Devs/theirs", "+", "delete", "Devs/f9"]);
        assert!(v.contains("moved") && !v.contains("f7 "), "{v}");
        assert_eq!(std::fs::read(&out).unwrap(), data);
        let left = local_read(&img, |v| {
            assert_eq!(v.read_file("Devs/theirs")?, data);
            assert!(v.read_file("Devs/f9").is_err());
            Ok(v.free_blocks())
        })
        .unwrap();
        assert!(xdf(&img, &["info"]).contains(&left.to_string()));
        // every kind of disk made by xdftool
        for dos in ["ofs", "ffs", "ofs+intl", "ffs+intl", "ffs+dircache"] {
            let img = dir.join("theirs.adf");
            let _ = std::fs::remove_file(&img);
            xdf(&img, &["create", "+", "format", "Theirs", dos, "+", "makedir", "T", "+", "write", src.to_str().unwrap(), "T/file"]);
            local_read(&img, |v| {
                assert_eq!(v.info().name, "Theirs");
                assert_eq!(v.read_file("t/FILE")?, data);
                Ok(())
            })
            .unwrap();
            let r = local_change(&img, |v| v.write_file("\u{e9}t\u{e9}", &data, None));
            assert_eq!(r.is_ok(), !dos.contains("dircache"));
            if r.is_ok() {
                scan(&img);
                assert!(xdf(&img, &["list"]).contains("file"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
