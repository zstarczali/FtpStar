//! A round trip against a real SMB server, ignored by default. Set
//! FILESTAR_SMB_HOST, FILESTAR_SMB_PORT (optional),
//! FILESTAR_SMB_SHARE, FILESTAR_SMB_USER and FILESTAR_SMB_PASS, then
//! `cargo test --test smb_live -- --ignored`.
//!
//! A throwaway Samba server: `docker run -d -p 1445:445 dperson/samba
//! -u "test;test" -s "share;/share;yes;no;no;test"`, then
//! FILESTAR_SMB_HOST=127.0.0.1 FILESTAR_SMB_PORT=1445 FILESTAR_SMB_SHARE=share
//! FILESTAR_SMB_USER=test FILESTAR_SMB_PASS=test.

use filestar_lib::conn::Conn;
use filestar_lib::settings::Site;
use filestar_lib::smb::Smb;
use filestar_lib::xfer::Progress;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn smb_round_trip() {
    let share = env("FILESTAR_SMB_SHARE");
    let site = Site {
        protocol: "smb".into(),
        host: env("FILESTAR_SMB_HOST"),
        port: env("FILESTAR_SMB_PORT").parse().unwrap_or(0),
        user: env("FILESTAR_SMB_USER"),
        ..Default::default()
    };
    let (smb, home) = Smb::open(&site, &env("FILESTAR_SMB_PASS")).await.expect("open");
    assert_eq!(home, "/");
    let conn = Conn::Smb(smb);
    let shares = conn.list("/").await.expect("list shares");
    assert!(shares.iter().any(|e| e.name.eq_ignore_ascii_case(&share) && e.dir), "{share} in {shares:?}");

    let base = format!("/{share}/filestar-test-{}", std::process::id());
    conn.mkdir(&base).await.expect("mkdir");
    conn.mkdir(&format!("{base}/sub")).await.expect("mkdir sub");

    // 3 MiB + a bit: several blocks
    let data: Vec<u8> = (0..3 * 1024 * 1024 + 123).map(|i| (i * 7 % 251) as u8).collect();
    let tmp = std::env::temp_dir().join(format!("filestar-smb-{}", std::process::id()));
    std::fs::write(&tmp, &data).unwrap();
    let p = || Progress::new(None, "t".into(), 0, Arc::new(AtomicBool::new(false)));
    conn.upload(&tmp.display().to_string(), &format!("{base}/sub/a.bin"), p()).await.expect("upload");
    // overwriting a longer file with a shorter one truncates it
    std::fs::write(&tmp, b"short").unwrap();
    conn.upload(&tmp.display().to_string(), &format!("{base}/b.txt"), p()).await.expect("upload b");

    let list = conn.list(&format!("{base}/sub")).await.expect("list sub");
    let a = list.iter().find(|e| e.name == "a.bin").expect("a.bin listed");
    assert_eq!(a.size, data.len() as u64);
    assert!(a.mtime.unwrap_or(0) > 1_600_000_000, "mtime {:?}", a.mtime);

    let back = std::env::temp_dir().join(format!("filestar-smb-back-{}", std::process::id()));
    let pr = p();
    conn.download(&format!("{base}/sub/a.bin"), &back.display().to_string(), pr.clone()).await.expect("download");
    assert_eq!(std::fs::read(&back).unwrap(), data);
    assert_eq!(pr.done(), data.len() as u64);

    conn.rename(&format!("{base}/b.txt"), &format!("{base}/sub/c.txt"), false).await.expect("rename");
    let names: Vec<String> = conn.list(&format!("{base}/sub")).await.unwrap().into_iter().map(|e| e.name).collect();
    assert!(names.contains(&"c.txt".to_string()), "{names:?}");
    assert!(conn.list(&format!("{base}/nope")).await.is_err());

    conn.remove(&base, true).await.expect("remove tree");
    let left: Vec<String> = conn.list(&format!("/{share}")).await.unwrap().into_iter().map(|e| e.name).collect();
    assert!(!left.iter().any(|n| base.ends_with(n.as_str())), "{left:?}");
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(&back);
    conn.close().await;
}

/// Lists the shares and the root of one, without writing anything:
/// `FILESTAR_SMB_HOST=… [FILESTAR_SMB_USER=… FILESTAR_SMB_PASS=…] FILESTAR_SMB_SHARE=…
/// cargo test --test smb_live smb_list -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn smb_list() {
    let site = Site {
        protocol: "smb".into(),
        host: env("FILESTAR_SMB_HOST"),
        port: env("FILESTAR_SMB_PORT").parse().unwrap_or(0),
        user: env("FILESTAR_SMB_USER"),
        ..Default::default()
    };
    let (smb, _) = Smb::open(&site, &env("FILESTAR_SMB_PASS")).await.expect("open");
    let conn = Conn::Smb(smb);
    let shares = conn.list("/").await.expect("list shares");
    println!("shares: {:?}", shares.iter().map(|e| &e.name).collect::<Vec<_>>());
    let share = env("FILESTAR_SMB_SHARE");
    if !share.is_empty() {
        for e in conn.list(&format!("/{share}")).await.expect("list share") {
            println!("{} {:>10} {}", if e.dir { "d" } else { "-" }, e.size, e.name);
        }
    }
    conn.close().await;
}
