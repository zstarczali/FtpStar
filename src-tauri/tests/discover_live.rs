//! Prints the SMB servers found on the local network; ignored by default:
//! `cargo test --test discover_live -- --ignored --nocapture`.

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn finds_smb_servers() {
    let found = filestar_lib::discover::smb_servers(std::time::Duration::from_secs(3)).await;
    for f in &found {
        println!("{:<30} {:<30} {:<16} {:>5} {}", f.name, f.host, f.ip, f.port, f.via);
    }
    println!("{} found", found.len());
}
