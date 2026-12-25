//! Against a real Ultimate on the network: ULTIMATE_HOST=192.168.0.195 cargo test --test ultimate_live -- --ignored

#[tokio::test]
#[ignore]
async fn status_and_ftp_list() {
    let host = std::env::var("ULTIMATE_HOST").expect("ULTIMATE_HOST");
    let site = filestar_lib::settings::Site { protocol: "ultimate".into(), host: host.clone(), ..Default::default() };
    let v = filestar_lib::ultimate::call(&site, serde_json::from_str(r#"{"op":"status"}"#).unwrap()).await.unwrap();
    println!("{v}");
    assert!(v["info"]["product"].is_string());
    let (ftp, home) = filestar_lib::ftp::Ftp::open(site, String::new()).await.unwrap();
    let list = ftp.list(&home).await.unwrap();
    println!("{:?}", list.iter().map(|e| &e.name).collect::<Vec<_>>());
    assert!(!list.is_empty());
}

/// Mounts, resets, LOADs and RUNs a disk image on the device:
/// ULTIMATE_HOST=… ULTIMATE_DISK=/USB1/x.d81 cargo test --test ultimate_live run_disk -- --ignored
#[tokio::test]
#[ignore]
async fn run_disk() {
    let host = std::env::var("ULTIMATE_HOST").expect("ULTIMATE_HOST");
    let disk = std::env::var("ULTIMATE_DISK").expect("ULTIMATE_DISK");
    let site = filestar_lib::settings::Site { protocol: "ultimate".into(), host, ..Default::default() };
    let req = serde_json::from_value(serde_json::json!({ "op": "run_disk", "file": disk })).unwrap();
    let v = filestar_lib::ultimate::call(&site, req).await.unwrap();
    println!("{v}");
}

/// Builds a D64 with 10 PRINT"FTPSTAR OK", uploads it to /Temp and runs it:
/// ULTIMATE_HOST=… cargo test --test ultimate_live run_temp_disk -- --ignored
#[tokio::test]
#[ignore]
async fn run_temp_disk() {
    let host = std::env::var("ULTIMATE_HOST").expect("ULTIMATE_HOST");
    let dir = std::env::temp_dir().join("filestar-ult-test");
    let _ = std::fs::create_dir_all(&dir);
    let local = dir.join("ftpstar.d64");
    let local_s = local.to_string_lossy().into_owned();
    let _ = std::fs::remove_file(&local);
    filestar_lib::cbm::create(&local_s, "d64", b"FTPSTAR", b"FS").unwrap();
    // $0801: link, line 10, PRINT "FTPSTAR OK", end
    let mut prg = vec![0x01, 0x08, 0x13, 0x08, 0x0A, 0x00, 0x99, b'"'];
    prg.extend(b"FTPSTAR OK\"");
    prg.extend([0, 0, 0]);
    filestar_lib::cbm::local_change(&local, |img| img.write_file("hello.prg", &prg)).unwrap();
    let site = filestar_lib::settings::Site { protocol: "ultimate".into(), host, ..Default::default() };
    let (ftp, _) = filestar_lib::ftp::Ftp::open(site.clone(), String::new()).await.unwrap();
    let p = filestar_lib::xfer::Progress::new(None, "t".into(), 0, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
    ftp.upload(&local_s, "/Temp/ftpstar.d64", p).await.unwrap();
    ftp.close().await;
    let req = serde_json::from_value(serde_json::json!({ "op": "run_disk", "file": "/Temp/ftpstar.d64" })).unwrap();
    let v = filestar_lib::ultimate::call(&site, req).await.unwrap();
    println!("{v}");
}
