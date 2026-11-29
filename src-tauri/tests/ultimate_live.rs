//! Against a real Ultimate on the network: ULTIMATE_HOST=192.168.0.195 cargo test --test ultimate_live -- --ignored

#[tokio::test]
#[ignore]
async fn status_and_ftp_list() {
    let host = std::env::var("ULTIMATE_HOST").expect("ULTIMATE_HOST");
    let site = ftpstar_lib::settings::Site { protocol: "ultimate".into(), host: host.clone(), ..Default::default() };
    let v = ftpstar_lib::ultimate::call(&site, serde_json::from_str(r#"{"op":"status"}"#).unwrap()).await.unwrap();
    println!("{v}");
    assert!(v["info"]["product"].is_string());
    let (ftp, home) = ftpstar_lib::ftp::Ftp::open(site, String::new()).await.unwrap();
    let list = ftp.list(&home).await.unwrap();
    println!("{:?}", list.iter().map(|e| &e.name).collect::<Vec<_>>());
    assert!(!list.is_empty());
}
