//! Finding the PixaPlay receiver (PROTOCOL.md section 10).
//!
//! 1. UDP QUERY (`"PXC1"` + 0x01 + JSON) from one ephemeral socket to the subnet-directed broadcast of every
//!    IPv4 interface that is up, plus 192.168.137.255 (the Mobile Hotspot subnet), 255.255.255.255 and the
//!    last known projector by unicast. The ANNOUNCE reply (0x02) comes back to that socket, which Windows
//!    Firewall allows as the response to our own outbound flow. The datagram's source address is preferred
//!    over the `ip` in the JSON, as the spec says.
//! 2. Fallback when no ANNOUNCE arrives: a TCP connect to :47800 on the last known IP and the hotspot
//!    clients in the ARP table (closed at once; the receiver drops a connection without HELLO). Throttled to
//!    once per 10 s, so a projector without the UDP responder still gets found, without hammering it.
//!
//! Measured 2026-11-30 against the Zeb-Pixaplay 72 Plus on the hotspot: ANNOUNCE arrives 8 ms after QUERY.

use serde::Serialize;
use serde_json::Value;
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const TCP_PORT: u16 = 47800;
pub const UDP_PORT: u16 = 47801;
const HOTSPOT_BROADCAST: Ipv4Addr = Ipv4Addr::new(192, 168, 137, 255);

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Receiver {
    pub name: String,
    pub ip: String,
    pub port: u16,
    pub id: String,
    pub busy: bool,
    /// "udp" (ANNOUNCE) or "tcp" (port probe; name unknown)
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
/// One discovery at a time (UI poll + shortcut could overlap).
static RUNNING: Mutex<()> = Mutex::new(());

/// The projector found most recently in this session.
pub fn last() -> Option<Receiver> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Parse one datagram. Returns None unless it is a PXC1 ANNOUNCE.
pub fn parse_announce(buf: &[u8], src: Ipv4Addr) -> Option<Receiver> {
    if buf.len() < 5 || &buf[..4] != b"PXC1" || buf[4] != 0x02 {
        return None;
    }
    let v: Value = serde_json::from_slice(&buf[5..]).ok()?;
    let name = v.get("name").and_then(Value::as_str).unwrap_or("PixaPlay").trim().to_string();
    let port = v.get("port").and_then(Value::as_u64).filter(|p| *p > 0 && *p < 65536).unwrap_or(TCP_PORT as u64) as u16;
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
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
    let mut p = b"PXC1\x01".to_vec();
    p.extend_from_slice(serde_json::json!({ "name": name }).to_string().as_bytes());
    p
}

/// Directed broadcast address for an interface address and prefix length.
pub fn broadcast_of(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    if prefix == 0 || prefix >= 31 {
        return None;
    }
    let mask = u32::MAX << (32 - prefix as u32);
    Some(Ipv4Addr::from(u32::from(ip) | !mask))
}

/// (address, prefix) of every IPv4 unicast address on an interface that is up, loopback excluded.
fn interface_addresses() -> Vec<(Ipv4Addr, u8)> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    let mut out = Vec::new();
    let mut size: u32 = 16 * 1024;
    for _ in 0..3 {
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let p = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let err = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                std::ptr::null(),
                p,
                &mut size,
            )
        };
        if err == 111 {
            continue; // ERROR_BUFFER_OVERFLOW: size was updated
        }
        if err != 0 {
            return out;
        }
        let mut a = p;
        while !a.is_null() {
            let ad = unsafe { &*a };
            if ad.OperStatus == IfOperStatusUp && ad.IfType != 24 {
                let mut u = ad.FirstUnicastAddress;
                while !u.is_null() {
                    let ua = unsafe { &*u };
                    let sa = ua.Address.lpSockaddr;
                    if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                        let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                        let ip = Ipv4Addr::from(u32::from_be(unsafe { sin.sin_addr.S_un.S_addr }));
                        if !ip.is_loopback() && !ip.is_link_local() {
                            out.push((ip, ua.OnLinkPrefixLength));
                        }
                    }
                    u = ua.Next;
                }
            }
            a = ad.Next;
        }
        break;
    }
    out
}

/// Hotspot clients (192.168.137.2-254) from the ARP table.
fn arp_hotspot_clients() -> Vec<Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetIpNetTable, MIB_IPNETROW_LH, MIB_IPNETTABLE};
    let mut size: u32 = 0;
    unsafe { GetIpNetTable(std::ptr::null_mut(), &mut size, 0) };
    if size == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8) + 1];
    let t = buf.as_mut_ptr() as *mut MIB_IPNETTABLE;
    if unsafe { GetIpNetTable(t, &mut size, 1) } != 0 {
        return Vec::new();
    }
    let n = unsafe { (*t).dwNumEntries } as usize;
    let rows = unsafe { std::slice::from_raw_parts((*t).table.as_ptr() as *const MIB_IPNETROW_LH, n) };
    rows.iter()
        .filter(|r| unsafe { r.Anonymous.dwType } != 2) // 2 = invalid
        .map(|r| Ipv4Addr::from(u32::from_be(r.dwAddr)))
        .filter(|ip| {
            let o = ip.octets();
            o[0] == 192 && o[1] == 168 && o[2] == 137 && o[3] > 1 && o[3] < 255
        })
        .collect()
}

fn udp_query(hint: Option<Ipv4Addr>, wait: Duration) -> Vec<Receiver> {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return Vec::new() };
    let _ = sock.set_broadcast(true);
    let pkt = query_packet();
    let mut targets: Vec<Ipv4Addr> = interface_addresses().into_iter().filter_map(|(ip, p)| broadcast_of(ip, p)).collect();
    targets.push(HOTSPOT_BROADCAST);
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
                    // Others answer within milliseconds too; don't wait out the whole window.
                    deadline = deadline.min(Instant::now() + Duration::from_millis(150));
                }
            }
            Ok(_) => {}
            // Out of time.
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => break,
            // Windows reports an ICMP "port unreachable" for an earlier unicast send_to (the remembered IP
            // now belongs to a phone, say) as WSAECONNRESET on the next recv: the real ANNOUNCE may still
            // come, keep listening until the deadline.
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

/// One discovery round (blocking, ~10-700 ms). `hint` = the IP remembered from last time.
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
            for ip in arp_hotspot_clients() {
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
    // Prefer the hotspot projector, then a free one, then the one we used last.
    all.sort_by_key(|r| {
        (
            !r.ip.starts_with("192.168.137."),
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
    let d = tauri::async_runtime::spawn_blocking(move || run(hint)).await.unwrap_or(Discovery {
        found: None,
        others: Vec::new(),
        at_ms: crate::util::now_ms(),
        took_ms: 0,
    });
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
        let r = parse_announce(&b, Ipv4Addr::new(192, 168, 137, 50)).unwrap();
        assert_eq!(r.name, "Zeb-Pixaplay 72 Plus");
        assert_eq!(r.ip, "192.168.137.50"); // source address wins over the JSON ip
        assert!(r.hevc && !r.busy);
        assert_eq!(r.port, 47800);
        assert!(parse_announce(b"PXC1\x01{}", Ipv4Addr::LOCALHOST).is_none());
        assert!(parse_announce(b"PXC", Ipv4Addr::LOCALHOST).is_none());
        assert!(parse_announce(b"PXC1\x02not json", Ipv4Addr::LOCALHOST).is_none());
    }

    #[test]
    fn broadcast_math() {
        assert_eq!(broadcast_of(Ipv4Addr::new(192, 168, 137, 1), 24), Some(Ipv4Addr::new(192, 168, 137, 255)));
        assert_eq!(broadcast_of(Ipv4Addr::new(10, 188, 15, 7), 22), Some(Ipv4Addr::new(10, 188, 15, 255)));
        assert_eq!(broadcast_of(Ipv4Addr::new(10, 0, 0, 1), 32), None);
    }

    #[test]
    fn query_packet_shape() {
        let p = query_packet();
        assert_eq!(&p[..5], b"PXC1\x01");
        assert!(serde_json::from_slice::<Value>(&p[5..]).is_ok());
    }

    /// Real network, read-only: lists interfaces and runs one round.
    #[test]
    #[ignore = "cargo test discovery_live -- --ignored --nocapture"]
    fn discovery_live() {
        println!("{:?}", interface_addresses());
        println!("{:?}", arp_hotspot_clients());
        println!("{:?}", run(None));
    }
}
