//! Against a real ZX Spectrum Next (or CSpect with an emulated ESP). Start the
//! test, then type `.sync5 <this computer's address>` on the Next:
//! cargo test --test next_live -- --ignored --nocapture
//! It works in the folder /filestar-test of the SD card, and deletes it at the end.

use filestar_lib::next::{addresses, Next};
use filestar_lib::settings::Site;
use filestar_lib::xfer::Progress;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

const DIR: &str = "/filestar-test";

fn progress() -> Progress {
    Progress::new(None, "t".into(), 0, Arc::new(AtomicBool::new(false)))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn files() {
    println!("On the Next: .sync5 {}", addresses().join("  or  .sync5 "));
    let (n, home) = Next::open(&Site { id: "live".into(), ..Default::default() }, None, "s".into()).await.unwrap();
    println!("/: {:?}", n.list(&home).await.unwrap().iter().map(|e| (&e.name, e.dir, e.size)).collect::<Vec<_>>());
    let tmp = std::env::temp_dir().join(format!("filestar-next-live-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let (src, back) = (tmp.join("src"), tmp.join("back"));

    let _ = n.remove(DIR, true).await; // left by a failed run
    n.mkdir(DIR).await.unwrap();
    n.mkdir(&format!("{DIR}/a folder")).await.unwrap();
    for (len, name) in [(0usize, "empty.bin"), (1, "one.bin"), (4096, "a folder/exact.bin"), (300_001, "a folder/Long file name.nex")] {
        let data: Vec<u8> = (0..len).map(|i| (i * 7 + i / 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let remote = format!("{DIR}/{name}");
        let t = Instant::now();
        n.upload(src.to_str().unwrap(), &remote, progress()).await.unwrap();
        let up = t.elapsed();
        let t = Instant::now();
        n.download(&remote, back.to_str().unwrap(), progress()).await.unwrap();
        println!("{name}: {len} bytes, up {up:?}, down {:?}", t.elapsed());
        assert!(std::fs::read(&back).unwrap() == data, "{name} differs");
    }
    n.rename(&format!("{DIR}/one.bin"), &format!("{DIR}/a folder/renamed.bin")).await.unwrap();
    let l = n.list(&format!("{DIR}/a folder")).await.unwrap();
    assert_eq!(l.iter().map(|e| (e.name.as_str(), e.size)).collect::<Vec<_>>(), [("exact.bin", 4096), ("Long file name.nex", 300_001), ("renamed.bin", 1)]);
    assert!(n.list(&format!("{DIR}/none")).await.is_err());
    assert!(n.download(&format!("{DIR}/none"), back.to_str().unwrap(), progress()).await.is_err());

    // stop an upload half way: no half file stays, and the Next goes on
    std::fs::write(&src, vec![7u8; 3_000_000]).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let p = Progress::new(None, "t".into(), 0, stop.clone());
    let big = format!("{DIR}/big.bin");
    let (r, _) = tokio::join!(n.upload(src.to_str().unwrap(), &big, p.clone()), async {
        while p.done() < 20_000 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    assert_eq!(r.unwrap_err(), "CANCELLED");
    assert!(!n.list(DIR).await.unwrap().iter().any(|e| e.name == "big.bin"));

    n.remove(DIR, true).await.unwrap();
    assert!(!n.list("/").await.unwrap().iter().any(|e| e.name == "filestar-test"));
    n.close().await;
    let _ = std::fs::remove_dir_all(&tmp);
}
