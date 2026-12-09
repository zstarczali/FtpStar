//! Finding SMB servers on the local network, for the Site Manager.
//!
//! Two ways, at the same time:
//! - mDNS / Bonjour `_smb._tcp`: Macs, Samba with Avahi, most NAS boxes.
//! - WS-Discovery: Windows computers with network discovery on answer a
//!   multicast probe as a `pub:Computer` device.

use serde::Serialize;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

#[derive(Serialize, Clone, Debug)]
pub struct Found {
    /// what to show: the advertised name, else the address
    pub name: String,
    /// what goes into the Server field: a ".local" name or an IP address
    pub host: String,
    pub ip: String,
    pub port: u16,
    /// bonjour | windows
    pub via: String,
}

/// Looks for `wait` and gives every server found once, sorted by name.
pub async fn smb_servers(wait: Duration) -> Vec<Found> {
    let mdns = tokio::task::spawn_blocking(move || mdns(wait));
    let wsd = wsd(wait);
    let (mdns, wsd) = tokio::join!(mdns, wsd);
    let mut out: Vec<Found> = vec![];
    let mut seen = HashSet::new();
    // Bonjour first: it carries a name
    for f in mdns.unwrap_or_default().into_iter().chain(wsd) {
        if seen.insert(f.ip.clone()) {
            out.push(f);
        }
    }
    out.sort_by_key(|f| f.name.to_lowercase());
    out
}

fn mdns(wait: Duration) -> Vec<Found> {
    use mdns_sd::{ServiceDaemon, ServiceEvent};
    let Ok(daemon) = ServiceDaemon::new() else { return vec![] };
    let Ok(rx) = daemon.browse("_smb._tcp.local.") else {
        let _ = daemon.shutdown();
        return vec![];
    };
    let end = Instant::now() + wait;
    let mut out = vec![];
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(ServiceEvent::ServiceResolved(s)) => {
                let mut v4: Vec<Ipv4Addr> = s.get_addresses_v4().into_iter().collect();
                v4.sort_by_key(|ip| (ip.is_loopback(), ip.is_link_local(), *ip)); // a LAN address first
                let Some(ip) = v4.first() else { continue };
                let host = s.get_hostname().trim_end_matches('.').to_string();
                let name = mdns_sd::instance_name_unescaped(s.get_fullname());
                let name = name.strip_suffix("._smb._tcp.local.").unwrap_or(&name).to_string();
                out.push(Found {
                    name: if name.is_empty() { host.clone() } else { name },
                    host: if host.is_empty() { ip.to_string() } else { host },
                    ip: ip.to_string(),
                    port: s.get_port(),
                    via: "bonjour".into(),
                });
            }
            Ok(_) => {}
            Err(_) => break, // timed out, or the daemon stopped
        }
    }
    let _ = daemon.stop_browse("_smb._tcp.local.");
    let _ = daemon.shutdown();
    out
}

const WSD_ADDR: &str = "239.255.255.250:3702";

fn probe() -> Result<String, String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    let h = |r: std::ops::Range<usize>| b[r].iter().map(|x| format!("{x:02x}")).collect::<String>();
    let id = format!("{}-{}-{}-{}-{}", h(0..4), h(4..6), h(6..8), h(8..10), h(10..16));
    Ok(format!(
        r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:wsd="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:wsdp="http://schemas.xmlsoap.org/ws/2006/02/devprof"><soap:Header><wsa:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</wsa:To><wsa:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</wsa:Action><wsa:MessageID>urn:uuid:{id}</wsa:MessageID></soap:Header><soap:Body><wsd:Probe><wsd:Types>wsdp:Device</wsd:Types></wsd:Probe></soap:Body></soap:Envelope>"#
    ))
}

/// Windows computers: who answers the WS-Discovery probe as a computer.
async fn wsd(wait: Duration) -> Vec<Found> {
    let Ok(sock) = tokio::net::UdpSocket::bind("0.0.0.0:0").await else { return vec![] };
    let _ = sock.set_multicast_ttl_v4(2);
    let Ok(msg) = probe() else { return vec![] };
    let to: SocketAddr = WSD_ADDR.parse().unwrap();
    // UDP may lose one: send it twice
    for _ in 0..2 {
        let _ = sock.send_to(msg.as_bytes(), to).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let end = tokio::time::Instant::now() + wait;
    let mut out = vec![];
    let mut buf = vec![0u8; 65536];
    loop {
        let r = tokio::time::timeout_at(end, sock.recv_from(&mut buf)).await;
        let Ok(Ok((n, from))) = r else { break };
        let text = String::from_utf8_lossy(&buf[..n]);
        if !is_computer(&text) {
            continue; // printers, scanners, media players
        }
        let IpAddr::V4(ip) = from.ip() else { continue };
        if !out.iter().any(|f: &Found| f.ip == ip.to_string()) {
            out.push(Found { name: ip.to_string(), host: ip.to_string(), ip: ip.to_string(), port: 445, via: "windows".into() });
        }
    }
    // the computer names, asked from each at the same time
    let names = futures_util::future::join_all(out.iter().map(|f| netbios_name(f.ip.parse().unwrap()))).await;
    for (f, n) in out.iter_mut().zip(names) {
        if let Some(n) = n {
            f.name = n;
        }
    }
    out
}

/// The computer name of a Windows machine: a NetBIOS node status query (UDP 137).
async fn netbios_name(ip: Ipv4Addr) -> Option<String> {
    let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let mut q = vec![0x46, 0x53, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x20, b'C', b'K'];
    q.extend(std::iter::repeat_n(b'A', 30));
    q.extend([0, 0, 0x21, 0, 1]); // end of name, NBSTAT, IN
    sock.send_to(&q, (ip, 137)).await.ok()?;
    let mut buf = [0u8; 1024];
    let (n, _) = tokio::time::timeout(Duration::from_millis(800), sock.recv_from(&mut buf)).await.ok()?.ok()?;
    node_status_name(&buf[..n])
}

/// The first unique name of suffix 0x00 (the workstation name) in a node status reply.
fn node_status_name(r: &[u8]) -> Option<String> {
    let count = *r.get(56)? as usize;
    (0..count).find_map(|i| {
        let e = r.get(57 + i * 18..57 + i * 18 + 18)?;
        let group = e[16] & 0x80 != 0;
        (e[15] == 0 && !group).then(|| String::from_utf8_lossy(&e[..15]).trim_end().to_string()).filter(|s| !s.is_empty())
    })
}

/// A ProbeMatch of a Windows computer lists the type `pub:Computer`.
fn is_computer(reply: &str) -> bool {
    reply.contains("ProbeMatch") && reply.contains(":Computer")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_probe() {
        let p = probe().unwrap();
        assert!(p.contains("<wsd:Probe>") && p.contains("urn:uuid:"));
    }

    #[test]
    fn reads_a_node_status_reply() {
        let mut r = vec![0u8; 56];
        r.push(2);
        let entry = |name: &str, suffix: u8, flags: u8| {
            let mut e = format!("{name:<15}").into_bytes();
            e.extend([suffix, flags, 0]);
            e
        };
        r.extend(entry("WORKGROUP", 0, 0x84)); // a group name comes first
        r.extend(entry("DESKTOP-ABC", 0, 0x04));
        assert_eq!(node_status_name(&r).as_deref(), Some("DESKTOP-ABC"));
        assert_eq!(node_status_name(&r[..30]), None);
    }

    #[test]
    fn tells_computers_from_printers() {
        assert!(is_computer("<wsd:ProbeMatches><wsd:ProbeMatch><wsd:Types>wsdp:Device pub:Computer</wsd:Types>"));
        assert!(!is_computer("<wsd:ProbeMatches><wsd:ProbeMatch><wsd:Types>wsdp:Device wprt:PrintDeviceType</wsd:Types>"));
    }
}
