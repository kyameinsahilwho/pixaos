//! Finding the PixaPlay receiver on macOS (PROTOCOL.md section 10).
//!
//! 1. UDP QUERY (`"PXC1"` + 0x01 + JSON) from one ephemeral socket to the subnet-directed
//!    broadcast of every active IPv4 interface (via POSIX `getifaddrs`), plus 192.168.2.255
//!    (macOS Internet Sharing subnet), 255.255.255.255, and the last known projector IP.
//!    The datagram's source address wins over the JSON `ip`, per spec.
//! 2. Fallback when no ANNOUNCE arrives: TCP connect to :47800 on the last known IP and
//!    local ARP neighbors (`arp -an`), throttled to once every 10 s.

use serde::Serialize;
use serde_json::Value;
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const TCP_PORT: u16 = 47800;
pub const UDP_PORT: u16 = 47801;
/// Default subnet broadcast for macOS Internet Sharing (`bridge100`, 192.168.2.0/24).
const MAC_SHARING_BROADCAST: Ipv4Addr = Ipv4Addr::new(192, 168, 2, 255);

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Receiver {
    pub name: String,
    pub ip: String,
    pub port: u16,
    pub id: String,
    pub busy: bool,
    /// "udp" (ANNOUNCE) or "tcp" (port probe)
    pub via: String,
    pub hevc: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Discovery {
    pub found: Option<Receiver>,
    pub others: Vec<Receiver>,
    pub at_ms: u64,
    pub took_ms: u64,
}

static LAST: Mutex<Option<Receiver>> = Mutex::new(None);
static LAST_TCP_PROBE: Mutex<Option<Instant>> = Mutex::new(None);
static RUNNING: Mutex<()> = Mutex::new(());

pub fn last() -> Option<Receiver> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn parse_announce(buf: &[u8], src: Ipv4Addr) -> Option<Receiver> {
    if buf.len() < 5 || &buf[..4] != b"PXC1" || buf[4] != 0x02 {
        return None;
    }
    let v: Value = serde_json::from_slice(&buf[5..]).ok()?;
    let name = v.get("name").and_then(Value::as_str).unwrap_or("PixaPlay").trim().to_string();
    let port = v
        .get("port")
        .and_then(Value::as_u64)
        .filter(|p| *p > 0 && *p < 65536)
        .unwrap_or(TCP_PORT as u64) as u16;
    let hevc = v
        .get("video")
        .and_then(Value::as_array)
        .map(|a| a.iter().any(|c| c.get("codec").and_then(Value::as_str) == Some("hevc")))
        .unwrap_or(false);
    Some(Receiver {
        name: if name.is_empty() { "PixaPlay".into() } else { name },
        ip: src.to_string(),
        port,
        id: v.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
        busy: v.get("busy").and_then(Value::as_bool).unwrap_or(false),
        via: "udp".into(),
        hevc,
    })
}

pub fn query_packet() -> Vec<u8> {
    let name = crate::util::computer_name();
    let mut p = b"PXC1\x01".to_vec();
    p.extend_from_slice(serde_json::json!({ "name": name }).to_string().as_bytes());
    p
}

pub fn broadcast_of(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    if prefix == 0 || prefix >= 31 {
        return None;
    }
    let mask = u32::MAX << (32 - prefix as u32);
    Some(Ipv4Addr::from(u32::from(ip) | !mask))
}

/// (address, prefix) of every active non-loopback IPv4 interface via POSIX `getifaddrs`.
pub fn interface_addresses() -> Vec<(Ipv4Addr, u8)> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 || head.is_null() {
        return out;
    }
    let mut cur = head;
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        let is_up = (ifa.ifa_flags as i32) & libc::IFF_UP != 0;
        let is_lo = (ifa.ifa_flags as i32) & libc::IFF_LOOPBACK != 0;
        if is_up && !is_lo && !ifa.ifa_addr.is_null() {
            let sa = unsafe { &*ifa.ifa_addr };
            if sa.sa_family as i32 == libc::AF_INET {
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                let prefix = if !ifa.ifa_netmask.is_null() {
                    let m = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in) };
                    u32::from_be(m.sin_addr.s_addr).count_ones() as u8
                } else {
                    24
                };
                if !ip.is_loopback() && !ip.is_link_local() {
                    out.push((ip, prefix));
                }
            }
        }
        cur = ifa.ifa_next;
    }
    unsafe { libc::freeifaddrs(head) };
    out
}

/// Parse IPv4 candidates from `arp -an` output (prioritising 192.168.2.x macOS Internet Sharing clients).
pub fn parse_arp_output(raw: &str) -> Vec<Ipv4Addr> {
    let mut sharing = Vec::new();
    let mut other = Vec::new();
    for line in raw.lines() {
        if line.contains("incomplete") {
            continue;
        }
        if let Some(start) = line.find('(') {
            if let Some(end) = line[start + 1..].find(')') {
                if let Ok(ip) = line[start + 1..start + 1 + end].parse::<Ipv4Addr>() {
                    let o = ip.octets();
                    if ip.is_loopback() || ip.is_multicast() || ip.is_broadcast() || o[3] == 255 || o[3] == 0 {
                        continue;
                    }
                    if o[0] == 192 && o[1] == 168 && o[2] == 2 && o[3] > 1 {
                        sharing.push(ip);
                    } else if ip.is_private() {
                        other.push(ip);
                    }
                }
            }
        }
    }
    sharing.extend(other);
    sharing.sort();
    sharing.dedup();
    sharing
}

fn arp_clients() -> Vec<Ipv4Addr> {
    Command::new("arp")
        .arg("-an")
        .output()
        .ok()
        .map(|o| parse_arp_output(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

fn udp_query(hint: Option<Ipv4Addr>, wait: Duration) -> Vec<Receiver> {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return Vec::new() };
    let _ = sock.set_broadcast(true);
    let pkt = query_packet();
    let mut targets: Vec<Ipv4Addr> = interface_addresses()
        .into_iter()
        .filter_map(|(ip, p)| broadcast_of(ip, p))
        .collect();
    targets.push(MAC_SHARING_BROADCAST);
    targets.push(Ipv4Addr::BROADCAST);
    if let Some(h) = hint {
        targets.push(h);
    }
    targets.sort();
    targets.dedup();
    for t in &targets {
        let _ = sock.send_to(&pkt, SocketAddrV4::new(*t, UDP_PORT));
    }
    let mut found: Vec<Receiver> = Vec::new();
    let start = Instant::now();
    let mut deadline = start + wait;
    let mut buf = [0u8; 2048];
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        let _ = sock.set_read_timeout(Some(left));
        match sock.recv_from(&mut buf) {
            Ok((n, std::net::SocketAddr::V4(src))) => {
                if let Some(r) = parse_announce(&buf[..n], *src.ip()) {
                    if !found.iter().any(|f| f.ip == r.ip) {
                        found.push(r);
                    }
                    deadline = deadline.min(Instant::now() + Duration::from_millis(150));
                }
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => break,
            Err(_) => continue,
        }
    }
    found
}

fn tcp_probe(cands: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    let (tx, rx) = std::sync::mpsc::channel();
    for ip in cands.iter().copied().take(16) {
        let tx = tx.clone();
        let _ = std::thread::Builder::new().name("pixacast-probe".into()).spawn(move || {
            let addr = std::net::SocketAddr::V4(SocketAddrV4::new(ip, TCP_PORT));
            if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) {
                let _ = s.shutdown(std::net::Shutdown::Both);
                let _ = tx.send(ip);
            }
        });
    }
    drop(tx);
    rx.recv_timeout(Duration::from_millis(700)).ok()
}

pub fn run(hint: Option<String>) -> Discovery {
    let _g = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let t0 = Instant::now();
    let hint_ip = hint.as_deref().and_then(|h| h.parse::<Ipv4Addr>().ok());
    let mut all = udp_query(hint_ip, Duration::from_millis(700));
    if all.is_empty() {
        let due = {
            let mut g = LAST_TCP_PROBE.lock().unwrap_or_else(|e| e.into_inner());
            let due = g.is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
            if due {
                *g = Some(Instant::now());
            }
            due
        };
        if due {
            let mut cands: Vec<Ipv4Addr> = hint_ip.into_iter().collect();
            for ip in arp_clients() {
                if !cands.contains(&ip) {
                    cands.push(ip);
                }
            }
            if let Some(ip) = tcp_probe(&cands) {
                let prev = last().filter(|r| r.ip == ip.to_string());
                all.push(Receiver {
                    name: prev.as_ref().map(|r| r.name.clone()).unwrap_or_else(|| "PixaPlay".into()),
                    ip: ip.to_string(),
                    port: TCP_PORT,
                    id: prev.map(|r| r.id).unwrap_or_default(),
                    busy: false,
                    via: "tcp".into(),
                    hevc: true,
                });
            }
        }
    }
    // Prefer Mac Internet Sharing subnet (192.168.2.x), then free projector, then last used.
    all.sort_by_key(|r| {
        (
            !r.ip.starts_with("192.168.2."),
            r.busy,
            Some(r.ip.as_str()) != hint.as_deref(),
        )
    });
    let found = all.first().cloned();
    if let Some(f) = &found {
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(f.clone());
        crate::prefs::remember_projector(&f.ip, &f.name);
    }
    let others = all.into_iter().skip(1).collect();
    Discovery { found, others, at_ms: crate::util::now_ms(), took_ms: t0.elapsed().as_millis() as u64 }
}

#[tauri::command]
pub async fn discover(app: tauri::AppHandle) -> Discovery {
    use tauri::Emitter;
    let hint = crate::prefs::load().last_ip;
    let d = tauri::async_runtime::spawn_blocking(move || run(hint))
        .await
        .unwrap_or(Discovery { found: None, others: Vec::new(), at_ms: crate::util::now_ms(), took_ms: 0 });
    let _ = app.emit("discovery", &d);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spec_announce() {
        let mut b = b"PXC1\x02".to_vec();
        b.extend_from_slice(br#"{"ver":1,"name":"Zeb-Pixaplay 72 Plus","id":"2f62","ip":"10.0.0.9","port":47800,"video":[{"codec":"h264"},{"codec":"hevc"}],"audio":["pcm_s16le"],"busy":false}"#);
        let r = parse_announce(&b, Ipv4Addr::new(192, 168, 2, 50)).unwrap();
        assert_eq!(r.name, "Zeb-Pixaplay 72 Plus");
        assert_eq!(r.ip, "192.168.2.50");
        assert!(r.hevc && !r.busy);
        assert_eq!(r.port, 47800);
        assert!(parse_announce(b"PXC1\x01{}", Ipv4Addr::LOCALHOST).is_none());
        assert!(parse_announce(b"PXC", Ipv4Addr::LOCALHOST).is_none());
        assert!(parse_announce(b"PXC1\x02not json", Ipv4Addr::LOCALHOST).is_none());
    }

    #[test]
    fn broadcast_math() {
        assert_eq!(broadcast_of(Ipv4Addr::new(192, 168, 2, 1), 24), Some(Ipv4Addr::new(192, 168, 2, 255)));
        assert_eq!(broadcast_of(Ipv4Addr::new(10, 188, 15, 7), 22), Some(Ipv4Addr::new(10, 188, 15, 255)));
        assert_eq!(broadcast_of(Ipv4Addr::new(10, 0, 0, 1), 32), None);
    }

    #[test]
    fn query_packet_shape() {
        let p = query_packet();
        assert_eq!(&p[..5], b"PXC1\x01");
        assert!(serde_json::from_slice::<Value>(&p[5..]).is_ok());
    }

    #[test]
    fn parses_mac_arp_output() {
        let sample = "\
? (192.168.2.15) at aa:bb:cc:dd:ee:ff on bridge100 ifscope [bridge]\n\
? (192.168.2.255) at ff:ff:ff:ff:ff:ff on bridge100 ifscope [bridge]\n\
? (192.168.1.42) at (incomplete) on en0 ifscope [ethernet]\n\
? (192.168.1.50) at 11:22:33:44:55:66 on en0 ifscope [ethernet]\n";
        let ips = parse_arp_output(sample);
        assert!(ips.contains(&Ipv4Addr::new(192, 168, 2, 15)));
        assert!(ips.contains(&Ipv4Addr::new(192, 168, 1, 50)));
        assert!(!ips.contains(&Ipv4Addr::new(192, 168, 2, 255)));
        assert!(!ips.contains(&Ipv4Addr::new(192, 168, 1, 42)));
    }
}
