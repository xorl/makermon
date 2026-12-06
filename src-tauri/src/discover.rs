//! LAN discovery: Bambu printers announce themselves over SSDP on UDP 2021;
//! Klipper/Moonraker doesn't announce by default, so probe the local /24.
//! GRBL/FluidNC: probe telnet (23) on the /24 with the realtime `?` status query, which is safe even mid-job.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdp},
    time::Duration,
};

use futures_util::future::join_all;
use serde::Serialize;
use serde_json::Value;
use socket2::{Domain, Protocol, Socket, Type};

#[derive(Serialize, Debug, PartialEq)]
pub struct Found {
    kind: &'static str,
    name: String,
    host: String,
    serial: Option<String>,
    url: Option<String>,
    model: Option<String>,
    /// GRBL/FluidNC telnet port.
    port: Option<u16>,
}

/// `skip`: CNC controllers already added, left out of the telnet probe.
pub async fn discover(http: &reqwest::Client, skip: &std::collections::HashSet<IpAddr>) -> Result<Vec<Found>, String> {
    let (bambu, klipper, cnc) = tokio::join!(bambu_ssdp(Duration::from_secs(8)), moonraker_scan(http), grbl_scan(skip));
    let mut out = bambu.map_err(|e| format!("Bambu discovery (UDP 2021, is Bambu Studio holding it?): {e}"))?;
    out.extend(klipper);
    out.extend(cnc);
    Ok(out)
}

async fn bambu_ssdp(wait: Duration) -> io::Result<Vec<Found>> {
    let sock = ssdp_socket()?;
    let mut found: Vec<Found> = vec![];
    let mut buf = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + wait;
    while let Ok(Ok((n, src))) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
        if let Some(f) = parse_ssdp(&String::from_utf8_lossy(&buf[..n]), src.ip()) {
            if !found.iter().any(|x| x.serial == f.serial) {
                found.push(f);
            }
        }
    }
    Ok(found)
}

fn ssdp_socket() -> io::Result<tokio::net::UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?; // share the port with Bambu Studio if it's running
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::from(([0, 0, 0, 0], 2021)).into())?;
    let _ = s.join_multicast_v4(&Ipv4Addr::new(239, 255, 255, 250), &Ipv4Addr::UNSPECIFIED);
    tokio::net::UdpSocket::from_std(s.into())
}

fn parse_ssdp(msg: &str, src: IpAddr) -> Option<Found> {
    let h = |key: &str| {
        msg.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(key).then(|| v.trim().to_string())
        })
    };
    if !h("NT")?.contains("bambulab") {
        return None;
    }
    Some(Found {
        kind: "bambu",
        name: h("DevName.bambu.com").unwrap_or_else(|| "Bambu printer".into()),
        host: h("Location").unwrap_or_else(|| src.to_string()),
        serial: h("USN"),
        url: None,
        model: h("DevModel.bambu.com"),
        port: None,
    })
}

// ponytail: assumes a /24 LAN; add a subnet field if someone's on a bigger network.
async fn moonraker_scan(http: &reqwest::Client) -> Vec<Found> {
    let Some(IpAddr::V4(me)) = local_ip() else { return vec![] };
    let [a, b, c, _] = me.octets();
    // Moonraker's own port first, then port 80 where Fluidd's nginx proxies the API.
    let probes = (1..=254u8)
        .flat_map(|d| [7125u16, 80].map(move |port| (Ipv4Addr::new(a, b, c, d), port)))
        .map(|(ip, port)| async move {
            let url = if port == 80 { format!("http://{ip}") } else { format!("http://{ip}:{port}") };
            let r = http.get(format!("{url}/printer/info")).timeout(Duration::from_millis(1500)).send().await.ok()?;
            let v: Value = r.json().await.ok()?;
            let name = v["result"]["hostname"].as_str()?.to_string();
            Some(Found { kind: "moonraker", name, host: ip.to_string(), url: Some(url), serial: None, model: None, port: None })
        });
    let mut out: Vec<Found> = vec![];
    for f in join_all(probes).await.into_iter().flatten() {
        if !out.iter().any(|x| x.host == f.host) {
            out.push(f);
        }
    }
    out
}

/// GRBL-family controllers with a telnet bridge on port 23 (FluidNC, grblHAL, ESP3D).
async fn grbl_scan(skip: &std::collections::HashSet<IpAddr>) -> Vec<Found> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Some(IpAddr::V4(me)) = local_ip() else { return vec![] };
    let [a, b, c, _] = me.octets();
    let probes = (1..=254u8).map(|d| Ipv4Addr::new(a, b, c, d)).filter(|ip| !skip.contains(&IpAddr::V4(*ip))).map(|ip| async move {
        let mut s = tokio::time::timeout(Duration::from_millis(800), tokio::net::TcpStream::connect((ip, 23))).await.ok()?.ok()?;
        s.write_all(b"?").await.ok()?;
        let (mut got, mut buf) = (Vec::new(), [0u8; 1024]);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        while let Ok(Ok(n)) = tokio::time::timeout_at(deadline, s.read(&mut buf)).await {
            got.extend_from_slice(&buf[..n]);
            if n == 0 || grbl_reply(&String::from_utf8_lossy(&got)) {
                break;
            }
        }
        let text = String::from_utf8_lossy(&got);
        if !grbl_reply(&text) {
            return None;
        }
        let fluid = text.contains("FluidNC");
        let name = format!("{} {ip}", if fluid { "FluidNC" } else { "GRBL" });
        Some(Found { kind: "grbl", name, host: ip.to_string(), serial: None, url: None, model: fluid.then(|| "FluidNC".into()), port: Some(23) })
    });
    join_all(probes).await.into_iter().flatten().collect()
}

/// Does this look like a GRBL status report, e.g. `<Idle|MPos:0.000,0.000,0.000|FS:0,0>`?
fn grbl_reply(text: &str) -> bool {
    const STATES: [&str; 9] = ["Idle", "Run", "Hold", "Jog", "Alarm", "Door", "Check", "Home", "Sleep"];
    text.split('<').skip(1).any(|r| STATES.iter().any(|st| r.starts_with(st)) && r.contains('|') && r.contains('>'))
}

/// The LAN address the OS would route through. No packet is sent.
fn local_ip() -> Option<IpAddr> {
    let s = StdUdp::bind("0.0.0.0:0").ok()?;
    s.connect("8.8.8.8:80").ok()?;
    Some(s.local_addr().ok()?.ip())
}

#[test]
fn recognises_grbl_replies() {
    assert!(grbl_reply("\u{fffd}\u{fffd}<Idle|MPos:0.000,0.000,0.000|FS:0,0>\r\n"));
    assert!(grbl_reply("Grbl 3.7 [FluidNC v3.7.8 '$' for help]\r\n<Run|WPos:1,2,3|FS:500,0>"));
    assert!(!grbl_reply("login: "));
    assert!(!grbl_reply("<html><body>Idle</body></html>"));
}

#[test]
fn parses_bambu_ssdp() {
    let msg = "NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1990\r\nLocation: 192.168.1.50\r\nNT: urn:bambulab-com:device:3dprinter:1\r\nUSN: 01P00A123\r\nDevModel.bambu.com: C12\r\nDevName.bambu.com: Shop P1S\r\n\r\n";
    let f = parse_ssdp(msg, "10.0.0.1".parse().unwrap()).unwrap();
    assert_eq!((f.name.as_str(), f.host.as_str(), f.serial.as_deref()), ("Shop P1S", "192.168.1.50", Some("01P00A123")));
    assert!(parse_ssdp("NOTIFY * HTTP/1.1\r\nNT: upnp:rootdevice\r\n", "10.0.0.1".parse().unwrap()).is_none());
}
