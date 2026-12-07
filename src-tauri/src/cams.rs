//! The optional extra camera each machine can have: an HTTP JPEG/MJPEG URL, an RTSP stream or an ONVIF camera.
//! RTSP (and ONVIF's stream) is decoded by the ffmpeg bundled with MakerMon, a sidecar next to the app binary,
//! built from pinned source by scripts/build-ffmpeg.sh. ONVIF snapshots need no ffmpeg.

use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{LazyLock, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tokio::{io::AsyncReadExt, time::timeout};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum CamKind {
    Http,
    Rtsp,
    Onvif,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Cam {
    pub kind: CamKind,
    /// http(s) snapshot/MJPEG URL, rtsp:// URL (without the password), or the ONVIF camera's address.
    pub url: String,
    #[serde(default)]
    pub user: String,
    /// Use this camera for thumbnails and Discord photos even though the machine has its own camera.
    #[serde(default)]
    pub photos: bool,
}

pub fn validate(c: &Cam) -> Result<(), String> {
    let u = c.url.trim();
    let ok = match c.kind {
        CamKind::Http => u.starts_with("http://") || u.starts_with("https://"),
        CamKind::Rtsp => u.starts_with("rtsp://") || u.starts_with("rtsps://"),
        CamKind::Onvif => !u.is_empty() && !u.contains(char::is_whitespace),
    };
    if !ok {
        return Err(match c.kind {
            CamKind::Http => "camera URL must start with http:// (a JPEG snapshot or MJPEG stream)",
            CamKind::Rtsp => "RTSP URL must start with rtsp://",
            CamKind::Onvif => "ONVIF camera needs its address, e.g. 192.168.1.80",
        }
        .into());
    }
    reqwest::Url::parse(&with_scheme(u)).map(drop).map_err(|e| format!("camera URL: {e}"))
}

fn with_scheme(u: &str) -> String {
    if u.contains("://") { u.to_string() } else { format!("http://{u}") }
}

/// The URL with user and password filled in (for ffmpeg, and HTTP cameras doing basic auth).
fn with_creds(url: &str, user: &str, pass: &str) -> String {
    let Ok(mut u) = reqwest::Url::parse(url) else { return url.to_string() };
    if !user.is_empty() {
        let _ = u.set_username(user);
        let _ = u.set_password(Some(pass).filter(|p| !p.is_empty()));
    }
    u.to_string()
}

/// Feed frames from the extra camera to `on_frame` until it returns false.
pub async fn stream(http: &reqwest::Client, cam: &Cam, pass: &str, live: bool, on_frame: impl FnMut(Vec<u8>) -> bool) -> Result<(), String> {
    match cam.kind {
        CamKind::Http => {
            let url = reqwest::Url::parse(&with_creds(cam.url.trim(), &cam.user, pass)).map_err(|e| e.to_string())?;
            crate::printers::http_camera(http, url, crate::printers::FAST_SNAPSHOTS, on_frame).await
        }
        CamKind::Rtsp => rtsp(&with_creds(cam.url.trim(), &cam.user, pass), live, pass, on_frame).await,
        CamKind::Onvif => {
            let o = onvif(http, cam, pass).await?;
            if !live || ffmpeg().is_none() {
                if let Some(snap) = &o.snapshot {
                    return poll_snapshots(http, snap, &cam.user, pass, live, on_frame).await;
                }
            }
            let uri = if live { o.live.as_ref().unwrap_or(&o.main) } else { &o.main };
            rtsp(&with_creds(uri, &cam.user, pass), live, pass, on_frame).await.inspect_err(|_| forget(cam))
        }
    }
}

// ---------- ffmpeg ----------

/// The bundled ffmpeg. Release builds use only that one (a system copy may be old and unpatched);
/// dev builds (`tauri dev` without the sidecar config) fall back to one on the PATH or from Homebrew.
pub fn ffmpeg() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let bundled = std::env::current_exe().ok()?.parent()?.join(name);
    if bundled.is_file() {
        return Some(bundled);
    }
    if !cfg!(debug_assertions) {
        return None;
    }
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// RTSP → ffmpeg → MJPEG on stdout, cut into JPEG frames. Live: 10 fps; otherwise as fast as the first frame comes.
async fn rtsp(url: &str, live: bool, pass: &str, mut on_frame: impl FnMut(Vec<u8>) -> bool) -> Result<(), String> {
    let bin = ffmpeg().ok_or("RTSP needs ffmpeg, which isn't bundled with this build")?;
    let vf = format!("fps={},scale='min(1280,iw)':-2", if live { 10 } else { 2 });
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-rtsp_transport", "tcp", "-timeout", "10000000", "-i", url])
        .args(["-an", "-sn", "-dn", "-vf", &vf, "-q:v", "6", "-f", "mjpeg", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console window flashing up
    let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let errors = tokio::spawn(async move {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s).await;
        s
    });
    let (mut buf, mut chunk) = (Vec::new(), vec![0u8; 64 * 1024]);
    loop {
        let n = timeout(Duration::from_secs(15), out.read(&mut chunk)).await.map_err(|_| "camera timed out".to_string())?.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        while let Some(jpg) = crate::printers::take_jpeg(&mut buf) {
            if !on_frame(jpg) {
                return Ok(()); // dropping `child` kills ffmpeg
            }
        }
        if buf.len() > 8 << 20 {
            return Err("camera stream: no JPEG frames from ffmpeg".into());
        }
    }
    let _ = child.wait().await;
    let msg = errors.await.unwrap_or_default();
    let last = msg.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("camera stream ended").trim();
    Err(redact(last, pass))
}

fn redact(s: &str, pass: &str) -> String {
    if pass.is_empty() { s.to_string() } else { s.replace(pass, "***") }
}

// ---------- HTTP snapshots with basic or digest auth (most IP cameras) ----------

async fn poll_snapshots(http: &reqwest::Client, url: &str, user: &str, pass: &str, live: bool, mut on_frame: impl FnMut(Vec<u8>) -> bool) -> Result<(), String> {
    loop {
        if !on_frame(get_auth(http, url, user, pass).await?) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(if live { 250 } else { 0 })).await; // ponytail: ~4 fps without ffmpeg
    }
}

async fn get_auth(http: &reqwest::Client, url: &str, user: &str, pass: &str) -> Result<Vec<u8>, String> {
    let send = |auth: Option<String>| {
        let mut r = http.get(url).timeout(Duration::from_secs(10));
        if let Some(a) = auth {
            r = r.header(reqwest::header::AUTHORIZATION, a);
        }
        r.send()
    };
    let mut r = send(None).await.map_err(|e| e.to_string())?;
    if r.status() == reqwest::StatusCode::UNAUTHORIZED && !user.is_empty() {
        let challenge = r.headers().get(reqwest::header::WWW_AUTHENTICATE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let path = reqwest::Url::parse(url).map(|u| format!("{}{}", u.path(), u.query().map(|q| format!("?{q}")).unwrap_or_default())).unwrap_or_else(|_| "/".into());
        let auth = if challenge.to_ascii_lowercase().starts_with("digest") {
            digest(&challenge, "GET", &path, user, pass)
        } else {
            format!("Basic {}", b64(format!("{user}:{pass}").as_bytes()))
        };
        r = send(Some(auth)).await.map_err(|e| e.to_string())?;
    }
    let r = r.error_for_status().map_err(|e| redact(&e.to_string(), pass))?;
    Ok(r.bytes().await.map_err(|e| e.to_string())?.to_vec())
}

/// RFC 7616 digest response (MD5, qop=auth or none).
fn digest(challenge: &str, method: &str, uri: &str, user: &str, pass: &str) -> String {
    let params = auth_params(challenge.trim().get(6..).unwrap_or(""));
    let field = |k: &str| params.iter().find(|(a, _)| a.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
    let (realm, nonce) = (field("realm").unwrap_or_default(), field("nonce").unwrap_or_default());
    let qop = field("qop").filter(|q| q.split(',').any(|x| x.trim() == "auth"));
    let md5 = |s: String| format!("{:x}", md5::compute(s));
    let ha1 = md5(format!("{user}:{realm}:{pass}"));
    let ha2 = md5(format!("{method}:{uri}"));
    let cnonce = hex(&random::<8>());
    let mut h = format!(r#"Digest username="{user}", realm="{realm}", nonce="{nonce}", uri="{uri}""#);
    if qop.is_some() {
        let resp = md5(format!("{ha1}:{nonce}:00000001:{cnonce}:auth:{ha2}"));
        h += &format!(r#", qop=auth, nc=00000001, cnonce="{cnonce}", response="{resp}""#);
    } else {
        h += &format!(r#", response="{}""#, md5(format!("{ha1}:{nonce}:{ha2}")));
    }
    if let Some(o) = field("opaque") {
        h += &format!(r#", opaque="{o}""#);
    }
    h
}

/// `realm="a, b", qop="auth,auth-int", nonce=xyz` → pairs, honouring quotes.
fn auth_params(s: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut rest = s.trim();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim().trim_start_matches(',').trim().to_string();
        rest = rest[eq + 1..].trim_start();
        let val;
        if let Some(r) = rest.strip_prefix('"') {
            let end = r.find('"').unwrap_or(r.len());
            val = r[..end].to_string();
            rest = r.get(end + 1..).unwrap_or("");
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            val = rest[..end].trim().to_string();
            rest = &rest[end..];
        }
        out.push((key, val));
        rest = rest.trim_start().trim_start_matches(',');
    }
    out
}

// ---------- ONVIF ----------

#[derive(Clone)]
struct Onvif {
    /// RTSP URI of the first (main) profile.
    main: String,
    /// The second profile's stream (usually the low-res substream), used for live view to save CPU.
    live: Option<String>,
    snapshot: Option<String>,
}

/// Resolved ONVIF cameras, so thumbnails don't repeat four SOAP calls every time.
static ONVIF: LazyLock<Mutex<HashMap<String, Onvif>>> = LazyLock::new(Default::default);

fn cache_key(cam: &Cam) -> String {
    format!("{}|{}", cam.url.trim(), cam.user)
}
pub fn forget(cam: &Cam) {
    ONVIF.lock().unwrap().remove(&cache_key(cam));
}

async fn onvif(http: &reqwest::Client, cam: &Cam, pass: &str) -> Result<Onvif, String> {
    if let Some(o) = ONVIF.lock().unwrap().get(&cache_key(cam)) {
        return Ok(o.clone());
    }
    let base = with_scheme(cam.url.trim());
    let device = if reqwest::Url::parse(&base).map_err(|e| e.to_string())?.path().len() > 1 { base.clone() } else { format!("{}/onvif/device_service", base.trim_end_matches('/')) };
    let (user, pass) = (cam.user.as_str(), pass);
    let caps = soap(http, &device, user, pass, r#"<GetCapabilities xmlns="http://www.onvif.org/ver10/device/wsdl"><Category>Media</Category></GetCapabilities>"#).await?;
    let media = after(&caps, "Media").and_then(|m| text(m, "XAddr")).unwrap_or(device.clone());
    let media = same_host(&media, &device);
    let profiles = soap(http, &media, user, pass, r#"<GetProfiles xmlns="http://www.onvif.org/ver10/media/wsdl"/>"#).await?;
    let tokens = profile_tokens(&profiles);
    let first = tokens.first().ok_or("ONVIF camera reported no media profiles")?;
    let stream_uri = |token: String| {
        let (http, media) = (http.clone(), media.clone());
        async move {
            let body = format!(
                r#"<GetStreamUri xmlns="http://www.onvif.org/ver10/media/wsdl"><StreamSetup><Stream xmlns="http://www.onvif.org/ver10/schema">RTP-Unicast</Stream><Transport xmlns="http://www.onvif.org/ver10/schema"><Protocol>RTSP</Protocol></Transport></StreamSetup><ProfileToken>{token}</ProfileToken></GetStreamUri>"#
            );
            soap(&http, &media, user, pass, &body).await.ok().and_then(|x| text(&x, "Uri")).map(|u| same_host(&u, &media))
        }
    };
    let main = stream_uri(first.clone()).await.ok_or("ONVIF camera gave no stream address")?;
    let live = match tokens.get(1) {
        Some(t) => stream_uri(t.clone()).await,
        None => None,
    };
    let snap_body = format!(r#"<GetSnapshotUri xmlns="http://www.onvif.org/ver10/media/wsdl"><ProfileToken>{first}</ProfileToken></GetSnapshotUri>"#);
    let snapshot = soap(http, &media, user, pass, &snap_body).await.ok().and_then(|x| text(&x, "Uri")).map(|u| same_host(&u, &media));
    let o = Onvif { main, live, snapshot };
    ONVIF.lock().unwrap().insert(cache_key(cam), o.clone());
    Ok(o)
}

/// Cameras often report their own idea of their address (another interface, 0.0.0.0, a NAT-internal IP);
/// the address the user reached it at is the one that works.
fn same_host(uri: &str, reached: &str) -> String {
    let (Ok(mut u), Ok(r)) = (reqwest::Url::parse(uri), reqwest::Url::parse(reached)) else { return uri.to_string() };
    if let Some(h) = r.host_str() {
        let _ = u.set_host(Some(h));
    }
    u.to_string()
}

async fn soap(http: &reqwest::Client, url: &str, user: &str, pass: &str, body: &str) -> Result<String, String> {
    let security = if user.is_empty() { String::new() } else { ws_security(user, pass, &random::<16>(), &iso_now()) };
    let env = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Header>{security}</s:Header><s:Body>{body}</s:Body></s:Envelope>"#
    );
    let r = http
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/soap+xml; charset=utf-8")
        .body(env)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| format!("ONVIF: {e}"))?;
    let status = r.status();
    let text = r.text().await.map_err(|e| e.to_string())?;
    if status.is_success() {
        return Ok(text);
    }
    let reason = after(&text, "Reason").and_then(|r| crate::cams::text(r, "Text")).unwrap_or_else(|| status.to_string());
    Err(if status == reqwest::StatusCode::UNAUTHORIZED || reason.contains("NotAuthorized") || reason.to_lowercase().contains("auth") {
        "ONVIF: wrong username or password (or the camera's clock is far off)".into()
    } else {
        format!("ONVIF: {reason}")
    })
}

/// WS-Security UsernameToken with PasswordDigest = Base64(SHA1(nonce + created + password)).
fn ws_security(user: &str, pass: &str, nonce: &[u8], created: &str) -> String {
    let mut h = sha1_smol::Sha1::new();
    h.update(nonce);
    h.update(created.as_bytes());
    h.update(pass.as_bytes());
    let digest = b64(&h.digest().bytes());
    format!(
        r#"<Security s:mustUnderstand="1" xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd"><UsernameToken><Username>{}</Username><Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest">{digest}</Password><Nonce EncodingType="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary">{}</Nonce><Created xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd">{created}</Created></UsernameToken></Security>"#,
        xml_escape(user),
        b64(nonce)
    )
}

// ---------- ONVIF discovery (WS-Discovery multicast probe) ----------

#[derive(Serialize, Debug, PartialEq)]
pub struct FoundCam {
    pub name: String,
    /// Device service address to put in the camera's address field.
    pub url: String,
}

pub async fn discover() -> Result<Vec<FoundCam>, String> {
    let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await.map_err(|e| e.to_string())?;
    let id = hex(&random::<16>());
    let probe = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><e:Envelope xmlns:e="http://www.w3.org/2003/05/soap-envelope" xmlns:w="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:dn="http://www.onvif.org/ver10/network/wsdl"><e:Header><w:MessageID>uuid:{id}</w:MessageID><w:To e:mustUnderstand="true">urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To><w:Action e:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action></e:Header><e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body></e:Envelope>"#
    );
    sock.send_to(probe.as_bytes(), "239.255.255.250:3702").await.map_err(|e| e.to_string())?;
    let mut found: Vec<FoundCam> = vec![];
    let mut buf = vec![0u8; 16 * 1024];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while let Ok(Ok((n, _))) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
        if let Some(f) = parse_probe_match(&String::from_utf8_lossy(&buf[..n])) {
            if !found.iter().any(|x| x.url == f.url) {
                found.push(f);
            }
        }
    }
    Ok(found)
}

fn parse_probe_match(xml: &str) -> Option<FoundCam> {
    let addrs = text(xml, "XAddrs")?;
    // Prefer a plain IPv4 http address; cameras often list IPv6 and link-local ones too.
    let url = addrs.split_whitespace().find(|a| a.starts_with("http://") && !a.contains('[')).or_else(|| addrs.split_whitespace().next())?.to_string();
    let scopes = text(xml, "Scopes").unwrap_or_default();
    let scope = |k: &str| scopes.split_whitespace().find_map(|s| s.strip_prefix(&format!("onvif://www.onvif.org/{k}/"))).map(percent_decode);
    let host = reqwest::Url::parse(&url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default();
    let name = match (scope("name"), scope("hardware")) {
        (Some(n), Some(h)) if n != h => format!("{n} ({h}) {host}"),
        (Some(n), _) | (None, Some(n)) => format!("{n} {host}"),
        _ => format!("ONVIF camera {host}"),
    };
    Some(FoundCam { name, url })
}

// ---------- tiny XML/encoding helpers (the replies are small and flat; no XML crate needed) ----------

/// Text of the first element with this local name (any namespace prefix).
fn text(xml: &str, local: &str) -> Option<String> {
    let start = find_open(xml, local)?;
    let body = &xml[start..];
    let body = &body[body.find('>')? + 1..];
    let end = body.find("</")?;
    Some(xml_unescape(body[..end].trim()))
}

/// The document from the first element with this local name onwards.
fn after<'a>(xml: &'a str, local: &str) -> Option<&'a str> {
    find_open(xml, local).map(|i| &xml[i..])
}

fn find_open(xml: &str, local: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = xml[from..].find('<').map(|i| from + i) {
        let tag = &xml[i + 1..];
        let name_end = tag.find(|c: char| c.is_whitespace() || c == '>' || c == '/').unwrap_or(tag.len());
        let name = &tag[..name_end];
        if name.rsplit(':').next() == Some(local) && !name.starts_with('/') {
            return Some(i);
        }
        from = i + 1;
    }
    None
}

fn profile_tokens(xml: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = xml;
    while let Some(i) = find_open(rest, "Profiles") {
        let tag = &rest[i..];
        let open = &tag[..tag.find('>').unwrap_or(tag.len())];
        if let Some(t) = open.split("token=\"").nth(1).and_then(|t| t.split('"').next()) {
            out.push(xml_unescape(t));
        }
        rest = &tag[1..];
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}
fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok())) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(if c == b'+' { b' ' } else { c });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}
pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS random source");
    b
}

/// Current UTC time as 2026-12-06T21:04:05Z (ONVIF's Created). Cameras reject tokens if their clock is far off.
fn iso_now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    iso(secs)
}
fn iso(secs: u64) -> String {
    let (days, rem) = ((secs / 86400) as i64, secs % 86400);
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(b64(b"Man"), "TWFu");
        assert_eq!(b64(b"Ma"), "TWE=");
        assert_eq!(b64(b"M"), "TQ==");
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_796_590_000), "2026-12-06T20:46:40Z");
        assert_eq!(percent_decode("Front%20Door+Cam"), "Front Door Cam");
    }

    #[test]
    fn ws_security_digest() {
        // ONVIF Core spec example values: digest = Base64(SHA1(nonce + created + password)).
        let mut h = sha1_smol::Sha1::new();
        h.update(b"0123456789abcdef");
        h.update(b"2026-12-06T20:46:40Z");
        h.update(b"secret");
        let x = ws_security("admin", "secret", b"0123456789abcdef", "2026-12-06T20:46:40Z");
        assert!(x.contains(&format!(">{}</Password>", b64(&h.digest().bytes()))));
        assert!(x.contains("<Username>admin</Username>") && x.contains(&format!(">{}</Nonce>", b64(b"0123456789abcdef"))));
    }

    #[test]
    fn digest_auth() {
        // RFC 2617 §3.5 example (MD5, qop=auth): only the cnonce is ours, so check the fields around it.
        let h = digest(r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#, "GET", "/dir/index.html", "Mufasa", "Circle Of Life");
        assert!(h.starts_with(r#"Digest username="Mufasa", realm="testrealm@host.com", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", uri="/dir/index.html", qop=auth, nc=00000001"#));
        assert!(h.ends_with(r#"opaque="5ccc069c403ebaf9f0171e9517f40e41""#));
    }

    #[test]
    fn onvif_replies() {
        let caps = r#"<s:Envelope><s:Body><tds:GetCapabilitiesResponse><tds:Capabilities><tt:Analytics><tt:XAddr>http://10.0.0.5/onvif/analytics</tt:XAddr></tt:Analytics><tt:Media><tt:XAddr>http://10.0.0.5/onvif/Media</tt:XAddr></tt:Media></tds:Capabilities></tds:GetCapabilitiesResponse></s:Body></s:Envelope>"#;
        assert_eq!(after(caps, "Media").and_then(|m| text(m, "XAddr")).as_deref(), Some("http://10.0.0.5/onvif/Media"));
        let profiles = r#"<trt:GetProfilesResponse><trt:Profiles fixed="true" token="Profile_1"><tt:Name>main</tt:Name></trt:Profiles><trt:Profiles token="Profile_2"><tt:Name>sub</tt:Name></trt:Profiles></trt:GetProfilesResponse>"#;
        assert_eq!(profile_tokens(profiles), ["Profile_1", "Profile_2"]);
        let uri = r#"<trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>rtsp://10.0.0.5:554/Streaming/Channels/101?transportmode=unicast&amp;profile=Profile_1</tt:Uri></trt:MediaUri></trt:GetStreamUriResponse>"#;
        let u = text(uri, "Uri").unwrap();
        assert_eq!(u, "rtsp://10.0.0.5:554/Streaming/Channels/101?transportmode=unicast&profile=Profile_1");
        assert_eq!(same_host(&u, "http://192.168.1.80/onvif/Media"), "rtsp://192.168.1.80:554/Streaming/Channels/101?transportmode=unicast&profile=Profile_1");
        assert_eq!(with_creds("rtsp://192.168.1.80:554/s1", "admin", "p@ss"), "rtsp://admin:p%40ss@192.168.1.80:554/s1");
    }

    #[test]
    fn probe_match() {
        let m = r#"<SOAP-ENV:Envelope><SOAP-ENV:Body><d:ProbeMatches><d:ProbeMatch><d:Scopes>onvif://www.onvif.org/type/video_encoder onvif://www.onvif.org/name/Shop%20Cam onvif://www.onvif.org/hardware/C200</d:Scopes><d:XAddrs>http://[fe80::1]/onvif/device_service http://192.168.1.80:2020/onvif/device_service</d:XAddrs></d:ProbeMatch></d:ProbeMatches></SOAP-ENV:Body></SOAP-ENV:Envelope>"#;
        assert_eq!(parse_probe_match(m), Some(FoundCam { name: "Shop Cam (C200) 192.168.1.80".into(), url: "http://192.168.1.80:2020/onvif/device_service".into() }));
    }

    #[test]
    fn validates() {
        let c = |kind, url: &str| Cam { kind, url: url.into(), user: String::new(), photos: false };
        assert!(validate(&c(CamKind::Rtsp, "rtsp://192.168.1.80:554/stream1")).is_ok());
        assert!(validate(&c(CamKind::Rtsp, "http://x")).is_err());
        assert!(validate(&c(CamKind::Onvif, "192.168.1.80")).is_ok());
        assert!(validate(&c(CamKind::Http, "192.168.1.80/snap.jpg")).is_err());
    }
}
