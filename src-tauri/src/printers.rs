//! Printer protocols. Knows nothing about Tauri: each monitor reports through an `on` callback.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use rumqttc::{AsyncClient, EventLoop, MqttOptions, Packet, QoS, TlsConfiguration, Transport};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, SignatureScheme,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, UdpSocket},
    time::{interval, sleep, timeout, Instant},
};
use tokio_rustls::{client::TlsStream, TlsConnector};

#[derive(Serialize, Clone, Default, Debug, PartialEq)]
pub struct Status {
    pub id: String,
    pub name: String,
    pub online: bool,
    /// idle | printing | paused | done | failed | cancelled | "" (not seen yet)
    pub state: String,
    pub file: Option<String>,
    pub progress: Option<f64>,
    pub remaining_min: Option<f64>,
    pub layer: Option<String>,
    pub nozzle: Option<f64>,
    pub bed: Option<f64>,
    pub error: Option<String>,
    /// CNC only
    pub pos: Option<String>,
    pub feed: Option<f64>,
    pub spindle: Option<f64>,
    /// Watched through a sender: it shows the job running, but no lines have gone out or come back for the
    /// `sender_stall_s` setting. Where it stopped.
    pub stalled: Option<LineAt>,
    /// Watched through a sender: where a paused job stopped, and the sender's reason (an error, M0, a tool change).
    pub paused: Option<Pause>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Pause {
    pub at: Option<LineAt>,
    pub reason: Option<String>,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineAt {
    /// Last line the controller acknowledged: where the job stopped, for the sender's "start from line".
    pub line: u64,
    /// Lines sent; more than `line` when some went out but never got an answer.
    pub sent: u64,
    pub total: u64,
}

/// Which state changes are worth a notification.
pub fn transition(prev: &str, new: &str) -> Option<&'static str> {
    if prev == new || !matches!(prev, "printing" | "paused") {
        return None;
    }
    match new {
        "done" => Some("finished"),
        "failed" => Some("failed"),
        "cancelled" => Some("was cancelled"),
        "paused" => Some("paused"),
        "alarm" => Some("raised an alarm"),
        _ => None,
    }
}

/// Highest mark (<100) the progress crossed between two reports of the same running job.
/// 100 isn't handled here: it's the "finished" transition. Fresh connections (prev not printing) never fire,
/// so opening the app at 60% doesn't replay 25/50.
pub fn milestone(prev: &Status, new: &Status, marks: &[u8]) -> Option<u8> {
    if prev.state != "printing" || new.state != "printing" || prev.file != new.file {
        return None;
    }
    let (a, b) = (prev.progress?, new.progress?);
    marks.iter().copied().filter(|&m| m < 100 && a < m as f64 && b >= m as f64).max()
}

// ---------- Bambu: LAN-mode MQTT over TLS on 8883 ----------

/// The client is cheap to clone: keep one to send commands, hand the pair to `bambu()` to run the connection.
pub fn bambu_client(id: &str, host: &str, code: String) -> (AsyncClient, EventLoop) {
    let mut opts = MqttOptions::new(format!("makermon-{id}"), host, 8883);
    opts.set_credentials("bblp", code)
        .set_keep_alive(Duration::from_secs(30))
        .set_max_packet_size(1 << 20, 1 << 20) // full reports are tens of KB
        .set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(Arc::new(insecure_tls()))));
    AsyncClient::new(opts, 10)
}

pub async fn bambu(id: String, name: String, serial: String, client: AsyncClient, mut el: EventLoop, on: impl Fn(Status)) {
    let (report, request) = (format!("device/{serial}/report"), format!("device/{serial}/request"));
    // P1 series sends one full report on "pushall", then only deltas — so accumulate.
    let mut print = Map::new();
    let mut last = Status { id: id.clone(), name: name.clone(), ..Default::default() };
    loop {
        match el.poll().await {
            Ok(rumqttc::Event::Incoming(Packet::ConnAck(_))) => {
                let _ = client.subscribe(&report, QoS::AtMostOnce).await;
                let push = r#"{"pushing":{"sequence_id":"0","command":"pushall"}}"#;
                let _ = client.publish(&request, QoS::AtMostOnce, false, push).await;
            }
            Ok(rumqttc::Event::Incoming(Packet::Publish(p))) => {
                let Ok(v) = serde_json::from_slice::<Value>(&p.payload) else { continue };
                if let Some(Value::Object(delta)) = v.get("print") {
                    print.extend(delta.clone());
                    last = bambu_status(&id, &name, &print);
                    on(last.clone());
                }
            }
            Ok(_) => {}
            Err(e) => {
                // Keep last known values so a reconnect mid-print still fires "finished".
                last.online = false;
                last.error = Some(e.to_string());
                on(last.clone());
                sleep(Duration::from_secs(5)).await; // next poll() reconnects
            }
        }
    }
}

fn bambu_status(id: &str, name: &str, p: &Map<String, Value>) -> Status {
    let f = |k: &str| p.get(k).and_then(Value::as_f64);
    let state = match p.get("gcode_state").and_then(Value::as_str).unwrap_or("") {
        "RUNNING" | "PREPARE" | "SLICING" => "printing".into(),
        "PAUSE" => "paused".into(),
        "FINISH" => "done".into(),
        "FAILED" => "failed".into(), // also what a user cancel reports
        "IDLE" => "idle".into(),
        s => s.to_lowercase(),
    };
    let layer = match (f("layer_num"), f("total_layer_num")) {
        (Some(l), Some(t)) if t > 0.0 => Some(format!("{l}/{t}")),
        _ => None,
    };
    Status {
        id: id.into(),
        name: name.into(),
        online: true,
        state,
        file: p.get("subtask_name").and_then(Value::as_str).filter(|s| !s.is_empty()).map(Into::into),
        progress: f("mc_percent"),
        remaining_min: f("mc_remaining_time"),
        layer,
        nozzle: f("nozzle_temper"),
        bed: f("bed_temper"),
        error: bambu_errors(p),
        ..Default::default()
    }
}

/// `print_error` plus any active HMS alerts, translated via Bambu's code list.
fn bambu_errors(p: &Map<String, Value>) -> Option<String> {
    let print_error = p.get("print_error").and_then(Value::as_u64).filter(|&e| e != 0).map(crate::codes::bambu_error);
    let hms = p.get("hms").and_then(Value::as_array).into_iter().flatten().filter_map(|h| Some(crate::codes::bambu_hms(h["attr"].as_u64()?, h["code"].as_u64()?)));
    let all: Vec<String> = print_error.into_iter().chain(hms).collect();
    (!all.is_empty()).then(|| all.join("\n"))
}

/// P1-series camera: TLS on 6000, 80-byte auth, then frames of [16-byte header (LE u32 len) + JPEG].
/// ponytail: one printer connection per open camera view; the P1S may refuse a second one.
pub async fn bambu_camera(host: &str, code: &str, mut on_frame: impl FnMut(Vec<u8>) -> bool) -> io::Result<()> {
    let tcp = TcpStream::connect((host, 6000)).await?;
    let sni = ServerName::try_from(host.to_string()).map_err(io::Error::other)?;
    let mut tls = TlsConnector::from(Arc::new(insecure_tls())).connect(sni, tcp).await?;
    let mut auth = Vec::with_capacity(80);
    for n in [0x40u32, 0x3000, 0, 0] {
        auth.extend(n.to_le_bytes());
    }
    for s in ["bblp", code] {
        let mut b = s.as_bytes().to_vec();
        b.resize(32, 0);
        auth.extend(b);
    }
    // The P1S serves ONE camera viewer: with OrcaSlicer/Bambu Studio/Handy watching, it drops us right after TLS.
    let busy = |e: io::Error| match e.kind() {
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof => io::Error::other(
            "camera busy: the P1S allows one viewer at a time. Close the camera in OrcaSlicer / Bambu Studio / Bambu Handy",
        ),
        _ => e,
    };
    tls.write_all(&auth).await.map_err(busy)?;
    let mut first = true;
    loop {
        let frame = read_frame(&mut tls).await;
        let frame = if first { frame.map_err(busy)? } else { frame? };
        first = false;
        if !on_frame(frame) {
            return Ok(());
        }
    }
}

async fn read_frame(tls: &mut TlsStream<TcpStream>) -> io::Result<Vec<u8>> {
    let mut hdr = [0u8; 16];
    tls.read_exact(&mut hdr).await?;
    let len = u32::from_le_bytes(hdr[..4].try_into().unwrap()) as usize;
    if len > 8 << 20 {
        return Err(io::Error::other("bad camera frame length"));
    }
    let mut buf = vec![0; len];
    tls.read_exact(&mut buf).await?;
    Ok(buf)
}

// Bambu printers use a self-signed, X.509 *v1* per-device cert, which webpki refuses to parse at all
// (UnsupportedCertVersion). So skip both the chain and the handshake-signature checks: verifying a
// signature against a cert we don't trust proves nothing anyway.
// ponytail: LAN only; pin the printer's cert bytes on first connect (TOFU) if MITM on your LAN matters.
#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);
impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(&self, _: &CertificateDer, _: &[CertificateDer], _: &ServerName, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
fn insecure_tls() -> ClientConfig {
    let p = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    ClientConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerify(p)))
        .with_no_client_auth()
}

// ---------- Klipper / Moonraker (Snapmaker U1 behind Fluidd) ----------

async fn get_json(http: &reqwest::Client, url: &str, api_key: Option<&str>) -> Result<Value, String> {
    let mut req = http.get(url).timeout(Duration::from_secs(5));
    if let Some(k) = api_key {
        req = req.header("X-Api-Key", k);
    }
    let r = req.send().await.map_err(|e| e.to_string())?;
    let status = r.status();
    let v: Value = r.json().await.map_err(|e| format!("{status}: {e}"))?;
    if !status.is_success() {
        // Moonraker explains itself, e.g. {"error":{"message":"Klippy Host not connected"}}
        return Err(v["error"]["message"].as_str().map_or_else(|| status.to_string(), Into::into));
    }
    Ok(v)
}

// ponytail: HTTP poll every 3s; move to Moonraker's /websocket subscribe API for sub-second updates.
pub async fn moonraker(id: String, name: String, url: String, api_key: Option<String>, http: reqwest::Client, on: impl Fn(Status)) {
    // Klipper skips objects that don't exist, so asking for 4 extruders is safe on 1-tool machines.
    let q = format!(
        "{}/printer/objects/query?print_stats&virtual_sdcard&webhooks&heater_bed&toolhead&extruder&extruder1&extruder2&extruder3",
        url.trim_end_matches('/')
    );
    let mut last = Status { id: id.clone(), name: name.clone(), ..Default::default() };
    loop {
        match get_json(&http, &q, api_key.as_deref()).await {
            Ok(v) => last = moonraker_status(&id, &name, &v["result"]["status"]),
            Err(e) => {
                last.online = false;
                last.error = Some(e);
            }
        }
        on(last.clone());
        sleep(Duration::from_secs(3)).await;
    }
}

fn moonraker_status(id: &str, name: &str, s: &Value) -> Status {
    let ps = &s["print_stats"];
    let state = match ps["state"].as_str().unwrap_or("") {
        "complete" => "done",
        "error" => "failed",
        "standby" => "idle",
        other => other, // printing | paused | cancelled
    };
    let progress = s["virtual_sdcard"]["progress"].as_f64();
    let remaining_min = match (progress, ps["print_duration"].as_f64()) {
        (Some(p), Some(d)) if p > 0.01 => Some((d / p - d) / 60.0),
        _ => None,
    };
    let layer = match (ps["info"]["current_layer"].as_u64(), ps["info"]["total_layer"].as_u64()) {
        (Some(l), Some(t)) => Some(format!("{l}/{t}")),
        _ => None,
    };
    let ext = s["toolhead"]["extruder"].as_str().unwrap_or("extruder"); // U1 has 4 toolheads: show the active one
    Status {
        id: id.into(),
        name: name.into(),
        online: true,
        state: state.into(),
        file: ps["filename"].as_str().filter(|f| !f.is_empty()).map(Into::into),
        progress: progress.map(|p| p * 100.0),
        remaining_min,
        layer,
        nozzle: s[ext]["temperature"].as_f64(),
        bed: s["heater_bed"]["temperature"].as_f64(),
        // Print message first, else Klipper's own shutdown/error text (e.g. "MCU 'mcu' shutdown: Timer too close").
        error: ps["message"].as_str().filter(|m| !m.is_empty()).or_else(|| {
            s["webhooks"]["state_message"].as_str().filter(|_| matches!(s["webhooks"]["state"].as_str(), Some("shutdown" | "error")))
        }).map(|m| m.trim().to_string()),
        ..Default::default()
    }
}

/// Uses the first webcam configured in Fluidd/Moonraker.
/// ponytail: ~1 fps snapshot polling; parse the MJPEG stream_url instead if you want smooth video.
/// `live`: prefer a full-frame-rate MJPEG stream; otherwise the snapshot_url (one-off thumbnails).
/// Candidates are tried in order until one delivers a frame.
pub async fn moonraker_camera(http: &reqwest::Client, url: &str, api_key: Option<&str>, live: bool, on_frame: impl FnMut(Vec<u8>) -> bool) -> Result<(), String> {
    let (cam, web) = moonraker_webcam(http, url, api_key).await?;
    let r = webcam_frames(http, &cam, &web, live, on_frame).await;
    if r.is_err() {
        forget_webcam(url); // look it up again next time: it may have moved or been reconfigured
    }
    r
}

async fn webcam_frames(http: &reqwest::Client, cam: &Value, web: &reqwest::Url, live: bool, mut on_frame: impl FnMut(Vec<u8>) -> bool) -> Result<(), String> {
    let url = |k: &str| cam[k].as_str().filter(|s| !s.is_empty()).and_then(|s| web.join(s).ok());
    let (stream, snap) = (url("stream_url"), url("snapshot_url"));
    let mut tries: Vec<reqwest::Url> = Vec::new();
    if live {
        // WebRTC stream_urls (camera-streamer, e.g. the Snapmaker U1) are an HTML player page, not video;
        // camera-streamer serves the same feed as MJPEG next to it at stream.mjpg.
        match &stream {
            Some(s) if s.as_str().contains("webrtc") || cam["service"].as_str().is_some_and(|v| v.contains("webrtc")) => {
                tries.extend(s.join("stream.mjpg").ok());
            }
            Some(s) => tries.push(s.clone()),
            None => {}
        }
    }
    tries.extend(snap);
    let mut last = "webcam has no snapshot or stream URL".to_string();
    for u in tries {
        let mut got = false;
        match http_camera(http, u.clone(), FAST_SNAPSHOTS, |f| { got = true; on_frame(f) }).await {
            Err(e) if !got => last = format!("{e} ({u})"), // never produced a frame: try the next URL
            r => return r,
        }
    }
    Err(last)
}

/// Where each printer's webcam is (Moonraker URL → webcam entry, web UI base, when looked up). Camera traffic
/// (thumbnails every 20 s, live view, Discord photos, each WebRTC signaling message) goes straight to the camera
/// service with this, instead of asking Moonraker's API first every time.
static WEBCAMS: LazyLock<Mutex<HashMap<String, (Value, reqwest::Url, Instant)>>> = LazyLock::new(Default::default);
/// Re-ask Moonraker this often anyway, in case the webcam settings changed.
const WEBCAM_TTL: Duration = Duration::from_secs(600);

pub fn forget_webcam(url: &str) {
    WEBCAMS.lock().unwrap().remove(url.trim_end_matches('/'));
}

/// First enabled Fluidd webcam, plus the web UI base its relative URLs resolve against
/// (port 80, not Moonraker's port). Cached; see WEBCAMS.
async fn moonraker_webcam(http: &reqwest::Client, url: &str, api_key: Option<&str>) -> Result<(Value, reqwest::Url), String> {
    let base = url.trim_end_matches('/');
    if let Some((cam, web, at)) = WEBCAMS.lock().unwrap().get(base) {
        if at.elapsed() < WEBCAM_TTL {
            return Ok((cam.clone(), web.clone()));
        }
    }
    let v = get_json(http, &format!("{base}/server/webcams/list"), api_key).await?;
    let cam = v["result"]["webcams"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| w["enabled"].as_bool() != Some(false))
        .cloned()
        .ok_or("no webcam configured in Fluidd")?;
    let mut web = reqwest::Url::parse(base).map_err(|e| e.to_string())?;
    let _ = web.set_port(None);
    WEBCAMS.lock().unwrap().insert(base.to_string(), (cam.clone(), web.clone(), Instant::now()));
    Ok((cam, web))
}

/// Relay one camera-streamer WebRTC signaling message (request / answer / remote_candidate) and return its reply.
/// The webview can't POST to the printer itself: camera-streamer sends no CORS headers.
pub async fn moonraker_webrtc(http: &reqwest::Client, url: &str, api_key: Option<&str>, body: &Value) -> Result<Value, String> {
    let (cam, web) = moonraker_webcam(http, url, api_key).await?;
    let stream = cam["stream_url"].as_str().filter(|s| s.contains("webrtc") || cam["service"].as_str().is_some_and(|v| v.contains("webrtc")));
    let target = web.join(stream.ok_or("webcam isn't WebRTC")?).map_err(|e| e.to_string())?;
    let r = http.post(target).json(body).timeout(Duration::from_secs(10)).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string());
    if r.is_err() {
        forget_webcam(url);
    }
    r?.json().await.map_err(|e| e.to_string())
}

/// Snapshot-only cameras on a printer or a regular IP camera: up to ~10 fps.
pub const FAST_SNAPSHOTS: Duration = Duration::from_millis(100);
/// A CNC's own camera is often an ESP32-CAM, or ESP3D's camera on the controller itself: at most 2 fps.
pub const GENTLE_SNAPSHOTS: Duration = Duration::from_millis(500);

/// Any HTTP camera: an MJPEG stream (multipart/x-mixed-replace) is read at its full frame rate;
/// a plain JPEG URL is polled back to back, at most once per `every`.
pub async fn http_camera(http: &reqwest::Client, url: reqwest::Url, every: Duration, mut on_frame: impl FnMut(Vec<u8>) -> bool) -> Result<(), String> {
    const STALL: Duration = Duration::from_secs(10);
    let timed_out = |_| "camera timed out".to_string();
    loop {
        let mut r = timeout(STALL, http.get(url.clone()).send()).await.map_err(timed_out)?
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?;
        let ct = r.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if !ct.starts_with("multipart/") && !ct.starts_with("image/") && !ct.is_empty() {
            return Err(format!("not a camera image or MJPEG stream (got {ct})"));
        }
        if ct.starts_with("multipart/") {
            let mut buf = Vec::new();
            loop {
                let chunk = timeout(STALL, r.chunk()).await.map_err(timed_out)?.map_err(|e| e.to_string())?.ok_or("camera stream ended")?;
                buf.extend_from_slice(&chunk);
                while let Some(jpg) = take_jpeg(&mut buf) {
                    if !on_frame(jpg) {
                        return Ok(());
                    }
                }
                if buf.len() > 8 << 20 {
                    return Err("camera stream: no JPEG frames found".into());
                }
            }
        }
        let jpg = timeout(STALL, r.bytes()).await.map_err(timed_out)?.map_err(|e| e.to_string())?;
        if !on_frame(jpg.to_vec()) {
            return Ok(());
        }
        sleep(every).await;
    }
}

/// Cut the first complete JPEG (SOI FFD8 … EOI FFD9) out of an MJPEG byte stream, dropping the multipart headers before it.
/// ponytail: marker scan, not the part's Content-Length; a JPEG with an embedded EXIF thumbnail would be cut short.
pub(crate) fn take_jpeg(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let start = buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
    let end = start + 2 + buf[start + 2..].windows(2).position(|w| w == [0xFF, 0xD9])? + 2;
    let jpg = buf[start..end].to_vec();
    buf.drain(..end);
    Some(jpg)
}

// ---------- GRBL 1.1 CNC over TCP (FluidNC / grblHAL / ESP3D telnet bridges) or UDP ----------
// Monitor only: we just send the realtime `?` status query, which is safe even while gSender streams a job,
// as long as the bridge accepts a second client (FluidNC and grblHAL do; many ESP3D builds allow one).
// FluidNC extra: a job run from its SD card / flash adds `|SD:<percent>,<path>` to the status report, so those
// jobs get a file name, progress, an ETA and a real finished/cancelled result instead of the Run → Idle guess.

/// GRBL has no notion of a "job"; Run → Idle after this long counts as finished, shorter is a jog/MDI move.
/// ponytail: calibration knob, tune if short jobs go unnoticed or long manual moves notify.
pub(crate) const MIN_JOB: Duration = Duration::from_secs(30);
/// Status query rate while something is happening (job running or paused, jogging, homing)…
const POLL: Duration = Duration::from_millis(500);
/// …and while the machine sits idle: these are ESP32 controllers busy with WiFi and motion, so don't chatter.
const IDLE_POLL: Duration = Duration::from_secs(2);
const SILENCE: Duration = Duration::from_secs(5);

pub type Cmds = tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>;

pub async fn grbl(id: String, name: String, host: String, port: u16, udp: bool, mut cmds: Cmds, on: impl Fn(Status)) {
    let mut m = Grbl { last: Status { id, name, ..Default::default() }, ..Default::default() };
    loop {
        while cmds.try_recv().is_ok() {} // never replay a jog queued while we were disconnected
        let res = if udp { grbl_udp(&host, port, &mut m, &mut cmds, &on).await } else { grbl_tcp(&host, port, &mut m, &mut cmds, &on).await };
        let Err(e) = res;
        m.last.online = false;
        m.last.error = Some(e.to_string());
        on(m.last.clone());
        sleep(Duration::from_secs(5)).await;
    }
}

async fn grbl_tcp(host: &str, port: u16, m: &mut Grbl, cmds: &mut Cmds, on: &impl Fn(Status)) -> io::Result<std::convert::Infallible> {
    let tcp = timeout(Duration::from_secs(5), TcpStream::connect((host, port))).await.map_err(|_| io::Error::other("connect timed out"))??;
    let (r, mut w) = tcp.into_split();
    let mut r = BufReader::new(r);
    let (mut buf, mut tick, mut heard, mut sent) = (Vec::new(), interval(POLL), Instant::now(), None);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if heard.elapsed() > SILENCE { return Err(io::Error::other("no status reply — is this a GRBL port?")) }
                if m.poll_due(sent) { w.write_all(b"?").await?; sent = Some(Instant::now()); }
            }
            Some(c) = cmds.recv() => { w.write_all(&c).await?; sent = None; } // show the command's effect promptly
            n = r.read_until(b'\n', &mut buf) => { // cancel-safe: partial data stays in buf
                if n? == 0 { return Err(io::Error::other("connection closed")) }
                // lossy: telnet bridges may send non-UTF-8 negotiation bytes
                if m.feed(&String::from_utf8_lossy(&buf)) { heard = Instant::now(); on(m.last.clone()) }
                buf.clear();
            }
        }
    }
}

async fn grbl_udp(host: &str, port: u16, m: &mut Grbl, cmds: &mut Cmds, on: &impl Fn(Status)) -> io::Result<std::convert::Infallible> {
    let s = UdpSocket::bind("0.0.0.0:0").await?;
    s.connect((host, port)).await?;
    let (mut buf, mut tick, mut heard, mut sent) = ([0u8; 1500], interval(POLL), Instant::now(), None);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if heard.elapsed() > SILENCE { return Err(io::Error::other("no status reply — is this a GRBL port?")) }
                if m.poll_due(sent) { s.send(b"?").await?; sent = Some(Instant::now()); }
            }
            Some(c) = cmds.recv() => { s.send(&c).await?; sent = None; }
            n = s.recv(&mut buf) => {
                for line in String::from_utf8_lossy(&buf[..n?]).lines() {
                    if m.feed(line) { heard = Instant::now(); on(m.last.clone()) }
                }
            }
        }
    }
}

#[derive(Default)]
struct Grbl {
    last: Status,
    wco: [f64; 3],
    run_since: Option<Instant>,
    /// The running job is a FluidNC SD/flash file job (status reports carry `SD:`).
    sd_job: bool,
}

impl Grbl {
    /// Time for the next `?`: every POLL while something's happening, every IDLE_POLL at rest.
    fn poll_due(&self, sent: Option<Instant>) -> bool {
        let rest = matches!(self.last.state.as_str(), "idle" | "done" | "cancelled" | "alarm" | "sleep");
        let gap = if rest { IDLE_POLL } else { POLL };
        sent.is_none_or(|t| t.elapsed() + Duration::from_millis(50) >= gap) // slack: the tick isn't exact
    }

    /// Feed one line of GRBL output; true when it was a status report and `last` changed.
    fn feed(&mut self, line: &str) -> bool {
        let line = line.trim();
        if line.starts_with("ALARM:") || line.starts_with("error:") {
            self.last.error = Some(crate::codes::grbl(line));
            return false;
        }
        // FluidNC: [MSG:ERR: SD card not found]
        if let Some(m) = line.strip_prefix("[MSG:ERR:").and_then(|m| m.strip_suffix(']')) {
            self.last.error = Some(m.trim().to_string());
            return false;
        }
        // <Run|MPos:1.000,2.000,0.000|FS:500,8000|WCO:0.000,0.000,0.000>
        let Some(body) = line.strip_prefix('<').and_then(|l| l.strip_suffix('>')) else { return false };
        let mut fields = body.split('|');
        let raw = fields.next().unwrap_or("").split(':').next().unwrap_or(""); // "Hold:0" -> "Hold"
        let (mut mpos, mut wpos, mut sd) = (None, None, None);
        for f in fields {
            let Some((k, v)) = f.split_once(':') else { continue };
            if k == "SD" {
                sd = Some(v.to_string()); // "45.50,/sd/part.nc"
                continue;
            }
            let n: Vec<f64> = v.split(',').filter_map(|x| x.parse().ok()).collect();
            match k {
                "MPos" => mpos = Some(n),
                "WPos" => wpos = Some(n),
                "WCO" => n.iter().zip(&mut self.wco).for_each(|(v, w)| *w = *v), // only sent every few reports
                "FS" | "F" => {
                    self.last.feed = n.first().copied();
                    self.last.spindle = n.get(1).copied();
                }
                _ => {}
            }
        }
        // Show work coordinates like gSender does: WPos = MPos - WCO when the machine reports MPos.
        let w = wpos.or_else(|| mpos.map(|m| m.iter().zip(self.wco.iter().chain([0.0].iter().cycle())).map(|(m, o)| m - o).collect()));
        if let Some(w) = w.filter(|w| w.len() >= 3) {
            self.last.pos = Some(format!("X{:.3} Y{:.3} Z{:.3}", w[0], w[1], w[2]));
        }

        // "printing" is reused for a running job so the printer notification rules apply; the UI says "running".
        let prev = self.last.state.as_str();
        let state = match raw {
            "Run" => {
                if self.run_since.is_none() {
                    self.run_since = Some(Instant::now());
                    self.last.error = None;
                    (self.sd_job, self.last.progress, self.last.remaining_min, self.last.file) = (false, None, None, None);
                }
                "printing".into()
            }
            "Hold" | "Door" => "paused".into(),
            "Alarm" => "alarm".into(),
            "Idle" => match prev {
                // A file job knows how far it got: reading the whole file means finished, anything less was stopped.
                // FluidNC's % counts bytes read, which reaches 100 while the last buffered moves still run.
                "printing" | "paused" if self.sd_job => if self.last.progress.unwrap_or(0.0) >= 99.0 { "done" } else { "cancelled" }.into(),
                "printing" if self.run_since.is_some_and(|t| t.elapsed() >= MIN_JOB) => "done".into(),
                "paused" => "cancelled".into(), // feed hold then soft reset
                "done" | "cancelled" => prev.to_string(), // sticky until the next job, like the printers
                _ => "idle".into(),
            },
            other => other.to_lowercase(), // jog, home, check, sleep
        };
        if let Some(v) = sd.filter(|_| matches!(raw, "Run" | "Hold" | "Door")) {
            let (pct, path) = v.split_once(',').unwrap_or((&v, ""));
            if let Ok(p) = pct.trim().parse::<f64>() {
                let p = p.clamp(0.0, 100.0);
                self.last.progress = Some(p);
                // ETA from the pace so far; skip the first percent, it's mostly noise.
                let ran = self.run_since.map_or(0.0, |t| t.elapsed().as_secs_f64() / 60.0);
                self.last.remaining_min = (p >= 1.0 && p < 100.0).then(|| ran * (100.0 - p) / p);
            }
            if let Some(f) = path.trim().rsplit('/').next().filter(|f| !f.is_empty()) {
                self.last.file = Some(f.to_string());
            }
            self.sd_job = true;
        }
        match state.as_str() {
            "done" => (self.last.progress, self.last.remaining_min) = (Some(100.0).filter(|_| self.sd_job), None),
            "idle" => (self.sd_job, self.last.progress, self.last.remaining_min) = (false, None, None),
            _ => {}
        }
        if !matches!(raw, "Run" | "Hold" | "Door") {
            self.run_since = None;
        }
        self.last.state = state;
        self.last.online = true;
        true
    }
}

// ---------- control ----------

#[derive(Deserialize, Debug)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Pause,
    Resume,
    Stop,
    EStop,
    Home,
    Unlock,
    Reset,
    Light { on: bool },
    Speed { level: u8 },
    SpeedPct { pct: u16 },
    Override { spindle: bool, delta: i8 },
    Temp { bed: bool, target: f64 },
    Jog { axis: String, dist: f64, feed: f64 },
    Gcode { line: String },
}

/// Validation at the UI boundary, plus the one safety rule: nothing that moves the machine or
/// injects lines while a job runs (on GRBL that would also corrupt gSender's character-counted stream).
pub fn check(a: &Action, state: &str) -> Result<(), String> {
    let busy = matches!(state, "printing" | "paused");
    match a {
        Action::Home | Action::Jog { .. } | Action::Gcode { .. } | Action::Unlock if busy => Err("not while a job is running".into()),
        Action::Temp { bed, target } if !(0.0..=if *bed { 120.0 } else { 320.0 }).contains(target) => Err("temperature out of range".into()),
        Action::Jog { axis, dist, feed } if !matches!(axis.as_str(), "X" | "Y" | "Z") || dist.abs() > 100.0 || *dist == 0.0 || !(1.0..=20000.0).contains(feed) => {
            Err("bad jog".into())
        }
        Action::Gcode { line } if line.trim().is_empty() || line.len() > 256 || line.contains(['\n', '\r']) => Err("one G-code line, please".into()),
        Action::Speed { level } if !(1..=4).contains(level) => Err("speed level is 1-4".into()),
        Action::SpeedPct { pct } if !(10..=300).contains(pct) => Err("speed is 10-300%".into()),
        Action::Override { delta, .. } if ![-10, -1, 0, 1, 10].contains(delta) => Err("override step is ±1, ±10 or 0 (reset)".into()),
        _ => Ok(()),
    }
}

fn unsupported(a: &Action, kind: &str) -> String {
    format!("{a:?} isn't supported on {kind}")
}

fn jog_gcode(axis: &str, dist: f64, feed: f64) -> String {
    format!("G91\nG0 {axis}{dist} F{feed}\nG90")
}

pub fn bambu_send(client: &AsyncClient, serial: &str, a: &Action) -> Result<(), String> {
    let print = |cmd: &str, param: &str| serde_json::json!({ "print": { "sequence_id": "0", "command": cmd, "param": param } });
    let gcode = |g: String| print("gcode_line", &format!("{g}\n"));
    let msg = match a {
        Action::Pause => print("pause", ""),
        Action::Resume => print("resume", ""),
        Action::Stop => print("stop", ""),
        Action::Home => gcode("G28".into()),
        Action::Speed { level } => print("print_speed", &level.to_string()), // 1 silent · 2 standard · 3 sport · 4 ludicrous
        Action::Temp { bed, target } => gcode(format!("{} S{target:.0}", if *bed { "M140" } else { "M104" })),
        Action::Jog { axis, dist, feed } => gcode(jog_gcode(axis, *dist, *feed)),
        Action::Gcode { line } => gcode(line.clone()),
        Action::Light { on } => serde_json::json!({ "system": { "sequence_id": "0", "command": "ledctrl", "led_node": "chamber_light",
            "led_mode": if *on { "on" } else { "off" }, "led_on_time": 500, "led_off_time": 500, "loop_times": 0, "interval_time": 0 } }),
        _ => return Err(unsupported(a, "Bambu")),
    };
    client.try_publish(format!("device/{serial}/request"), QoS::AtMostOnce, false, msg.to_string()).map_err(|e| e.to_string())
}

pub async fn moonraker_control(http: &reqwest::Client, url: &str, api_key: Option<&str>, a: &Action) -> Result<(), String> {
    let script = |s: String| ("/printer/gcode/script", Some(s));
    let (path, script) = match a {
        Action::Pause => ("/printer/print/pause", None),
        Action::Resume => ("/printer/print/resume", None),
        Action::Stop => ("/printer/print/cancel", None),
        Action::EStop => ("/printer/emergency_stop", None),
        Action::Reset => ("/printer/firmware_restart", None),
        Action::Home => script("G28".into()),
        Action::SpeedPct { pct } => script(format!("M220 S{pct}")),
        Action::Temp { bed, target } => script(format!("{} S{target:.0}", if *bed { "M140" } else { "M104" })),
        Action::Jog { axis, dist, feed } => script(jog_gcode(axis, *dist, *feed)),
        Action::Gcode { line } => script(line.clone()),
        _ => return Err(unsupported(a, "Klipper")),
    };
    // gcode/script only answers once the G-code has run (homing can take a while).
    let mut req = http.post(format!("{}{path}", url.trim_end_matches('/'))).timeout(Duration::from_secs(90));
    if let Some(k) = api_key {
        req = req.header("X-Api-Key", k);
    }
    if let Some(s) = script {
        req = req.json(&serde_json::json!({ "script": s }));
    }
    let r = req.send().await.map_err(|e| e.to_string())?;
    if r.status().is_success() {
        return Ok(());
    }
    let status = r.status();
    let v: Value = r.json().await.unwrap_or_default();
    Err(v["error"]["message"].as_str().map_or_else(|| status.to_string(), Into::into))
}

pub fn grbl_bytes(a: &Action) -> Result<Vec<u8>, String> {
    Ok(match a {
        Action::Pause => b"!".to_vec(),  // realtime feed hold
        Action::Resume => b"~".to_vec(), // realtime cycle start
        Action::Stop | Action::EStop | Action::Reset => vec![0x18], // realtime soft reset
        // GRBL 1.1 realtime overrides: reset, +10, -10, +1, -1
        Action::Override { spindle, delta } => {
            let base = if *spindle { 0x99 } else { 0x90 };
            vec![base + [0, 10, -10, 1, -1].iter().position(|d| d == delta).unwrap() as u8]
        }
        Action::Home => b"$H\n".to_vec(),
        Action::Unlock => b"$X\n".to_vec(),
        Action::Jog { axis, dist, feed } => format!("$J=G91 G21 {axis}{dist} F{feed}\n").into_bytes(),
        Action::Gcode { line } => format!("{}\n", line.trim()).into_bytes(),
        _ => return Err(unsupported(a, "GRBL")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn notifies_only_on_meaningful_transitions() {
        assert_eq!(transition("printing", "done"), Some("finished"));
        assert_eq!(transition("paused", "cancelled"), Some("was cancelled"));
        assert_eq!(transition("printing", "paused"), Some("paused"));
        assert_eq!(transition("", "done"), None); // app start on an already-finished printer
        assert_eq!(transition("idle", "printing"), None);
        assert_eq!(transition("done", "done"), None);

        let s = |state: &str, p: f64| Status { state: state.into(), progress: Some(p), file: Some("a".into()), ..Default::default() };
        let m = [25, 50, 75, 100];
        assert_eq!(milestone(&s("printing", 24.0), &s("printing", 25.0), &m), Some(25));
        assert_eq!(milestone(&s("printing", 20.0), &s("printing", 60.0), &m), Some(50)); // jumped two: one notice
        assert_eq!(milestone(&s("printing", 25.0), &s("printing", 26.0), &m), None); // no repeat
        assert_eq!(milestone(&s("printing", 99.0), &s("printing", 100.0), &m), None); // 100 = "finished"
        assert_eq!(milestone(&s("", 0.0), &s("printing", 60.0), &m), None); // app opened mid-print
        assert_eq!(milestone(&s("paused", 24.0), &s("printing", 26.0), &m), None);
        assert_eq!(milestone(&s("printing", 24.0), &s("printing", 26.0), &[]), None);
    }

    #[test]
    fn parses_bambu_and_moonraker() {
        let b = json!({"gcode_state":"RUNNING","mc_percent":42,"mc_remaining_time":17,"layer_num":3,"total_layer_num":10,"subtask_name":"benchy","print_error":0});
        let s = bambu_status("1", "p1s", b.as_object().unwrap());
        assert_eq!((s.state.as_str(), s.progress, s.layer.as_deref(), s.error), ("printing", Some(42.0), Some("3/10"), None));

        let m = json!({"print_stats":{"state":"printing","filename":"a.gcode","print_duration":600.0,"message":"","info":{"current_layer":2,"total_layer":8}},
                       "virtual_sdcard":{"progress":0.5},"toolhead":{"extruder":"extruder2"},"extruder2":{"temperature":215.0}});
        let s = moonraker_status("2", "u1", &m);
        assert_eq!((s.state.as_str(), s.progress, s.remaining_min, s.nozzle), ("printing", Some(50.0), Some(10.0), Some(215.0)));
        assert_eq!(moonraker_status("2", "u1", &json!({"print_stats":{"state":"complete"}})).state, "done");
        let shut = json!({"print_stats":{"state":"error","message":""},"webhooks":{"state":"shutdown","state_message":"MCU 'mcu' shutdown: Timer too close\n"}});
        assert_eq!(moonraker_status("2", "u1", &shut).error.as_deref(), Some("MCU 'mcu' shutdown: Timer too close"));
    }

    #[tokio::test]
    async fn grbl_tcp_polls_fake_machine() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            s.write_all(b"\xff\xfb\x01Grbl 1.1h ['$' for help]\r\n").await.unwrap(); // telnet junk + banner
            let mut b = [0u8; 1];
            loop {
                s.read_exact(&mut b).await.unwrap();
                assert_eq!(&b, b"?"); // we must only ever send the realtime status query
                s.write_all(b"<Run|MPos:1.000,2.000,3.000|FS:600,10000>\r\n").await.unwrap();
            }
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_ctl, cmds) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(grbl("g".into(), "cnc".into(), "127.0.0.1".into(), port, false, cmds, move |s| { let _ = tx.send(s); }));
        let s = timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
        task.abort();
        assert_eq!((s.online, s.state.as_str(), s.pos.as_deref(), s.spindle), (true, "printing", Some("X1.000 Y2.000 Z3.000"), Some(10000.0)));
    }

    #[test]
    fn mjpeg_frames() {
        let mut buf = b"--frame\r\nContent-Type: image/jpeg\r\n\r\n\xFF\xD8ab\xFF\xD9\r\n--frame\r\n\r\n\xFF\xD8c".to_vec();
        assert_eq!(take_jpeg(&mut buf).as_deref(), Some(&b"\xFF\xD8ab\xFF\xD9"[..]));
        assert_eq!(take_jpeg(&mut buf), None); // second frame incomplete: wait for more bytes
        buf.extend_from_slice(b"\xFF\xD9");
        assert_eq!(take_jpeg(&mut buf).as_deref(), Some(&b"\xFF\xD8c\xFF\xD9"[..]));
        assert!(buf.is_empty());
    }

    #[test]
    fn control_rules_and_encoding() {
        let jog = Action::Jog { axis: "X".into(), dist: 10.0, feed: 1000.0 };
        assert!(check(&jog, "idle").is_ok());
        assert!(check(&jog, "printing").is_err());
        assert!(check(&Action::Pause, "printing").is_ok());
        assert!(check(&Action::Gcode { line: "G0 X1\n$H".into() }, "idle").is_err());
        assert!(check(&Action::Temp { bed: true, target: 200.0 }, "idle").is_err());
        assert!(check(&Action::Jog { axis: "A".into(), dist: 1.0, feed: 100.0 }, "idle").is_err());
        assert_eq!(grbl_bytes(&jog).unwrap(), b"$J=G91 G21 X10 F1000\n");
        assert_eq!(grbl_bytes(&Action::Stop).unwrap(), vec![0x18]);
        assert_eq!(grbl_bytes(&Action::Override { spindle: false, delta: -10 }).unwrap(), vec![0x92]);
        assert_eq!(grbl_bytes(&Action::Override { spindle: true, delta: 0 }).unwrap(), vec![0x99]);
        assert!(check(&Action::Override { spindle: true, delta: 10 }, "printing").is_ok());
        assert!(grbl_bytes(&Action::Light { on: true }).is_err());
        let a: Action = serde_json::from_str(r#"{"action":"temp","bed":false,"target":215}"#).unwrap();
        assert!(matches!(a, Action::Temp { bed: false, .. }));
    }

    #[test]
    fn grbl_job_lifecycle() {
        let mut g = Grbl::default();
        assert!(g.feed("<Idle|MPos:10.000,5.000,1.000|FS:0,0|WCO:2.000,1.000,0.500>"));
        assert_eq!((g.last.state.as_str(), g.last.pos.as_deref()), ("idle", Some("X8.000 Y4.000 Z0.500")));
        assert!(!g.feed("Grbl 1.1h ['$' for help]"));

        // a short MDI move is not a job
        g.feed("<Run|MPos:0,0,0|FS:500,0>");
        g.feed("<Idle|MPos:0,0,0|FS:0,0>");
        assert_eq!(g.last.state, "idle");

        // a long run then Idle is "done", and stays done
        g.feed("<Run|MPos:0,0,0|FS:800,12000>");
        assert_eq!((g.last.state.as_str(), g.last.feed, g.last.spindle), ("printing", Some(800.0), Some(12000.0)));
        g.run_since = Some(Instant::now() - MIN_JOB);
        g.feed("<Hold:0|MPos:0,0,0|FS:0,12000>");
        assert_eq!(g.last.state, "paused");
        g.feed("<Run|MPos:0,0,0|FS:800,12000>"); // resume keeps the original start time
        g.feed("<Idle|WPos:1.000,2.000,3.000|FS:0,0>");
        assert_eq!((g.last.state.as_str(), g.last.pos.as_deref()), ("done", Some("X1.000 Y2.000 Z3.000")));
        g.feed("<Idle|MPos:0,0,0|FS:0,0>");
        assert_eq!(g.last.state, "done");

        // hold then reset = cancelled; alarm is reported
        g.feed("<Run|MPos:0,0,0|FS:800,0>");
        g.feed("<Hold:1|MPos:0,0,0|FS:0,0>");
        g.feed("<Idle|MPos:0,0,0|FS:0,0>");
        assert_eq!(g.last.state, "cancelled");
        g.feed("ALARM:1");
        g.feed("<Alarm|MPos:0,0,0|FS:0,0>");
        assert_eq!(g.last.state, "alarm");
        assert!(g.last.error.as_deref().unwrap().starts_with("ALARM:1 Hard limit"));
        assert_eq!(transition("printing", "alarm"), Some("raised an alarm"));
    }

    #[tokio::test]
    async fn webcam_lookup_is_cached() {
        // A fake Moonraker that counts /server/webcams/list requests.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = r#"{"result":{"webcams":[{"enabled":true,"snapshot_url":"/webcam/?action=snapshot","stream_url":"/webcam/?action=stream"}]}}"#;
                let _ = s.write_all(format!("HTTP/1.1 200 OK
Content-Type: application/json
Content-Length: {}
Connection: close

{body}", body.len()).as_bytes()).await;
            }
        });
        let http = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}");
        let (cam, web) = moonraker_webcam(&http, &url, None).await.unwrap();
        assert_eq!(cam["snapshot_url"], "/webcam/?action=snapshot");
        assert_eq!(web.port(), None); // camera URLs resolve against the web UI (port 80), not Moonraker's port
        moonraker_webcam(&http, &format!("{url}/"), None).await.unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "second lookup must come from the cache");
        forget_webcam(&url);
        moonraker_webcam(&http, &url, None).await.unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2, "a forgotten webcam is looked up again");
    }

    #[test]
    fn grbl_polls_gently_at_rest() {
        let mut g = Grbl::default();
        let just = Some(Instant::now());
        let a_second_ago = Some(Instant::now() - Duration::from_secs(1));
        assert!(g.poll_due(None)); // first query / right after a command: at once
        assert!(g.poll_due(a_second_ago) && !g.poll_due(just)); // not seen yet: fast, to connect quickly
        g.feed("<Idle|MPos:0,0,0|FS:0,0>");
        assert!(!g.poll_due(a_second_ago)); // idle: every 2 s
        assert!(g.poll_due(Some(Instant::now() - IDLE_POLL)));
        g.feed("<Run|MPos:0,0,0|FS:500,0>");
        assert!(g.poll_due(Some(Instant::now() - POLL))); // running: every 0.5 s
    }

    #[test]
    fn fluidnc_sd_jobs() {
        let mut g = Grbl::default();
        g.feed("<Idle|MPos:0.000,0.000,0.000|FS:0,0>");
        // an SD job: file, progress and ETA from the status report; short jobs still count (it's a real file)
        g.feed("<Run|MPos:1.000,2.000,0.000|FS:1200,18000|SD:25.00,/sd/sign.nc>");
        assert_eq!((g.last.state.as_str(), g.last.progress, g.last.file.as_deref()), ("printing", Some(25.0), Some("sign.nc")));
        assert!(g.last.remaining_min.is_some());
        g.feed("<Run|MPos:1.000,2.000,0.000|FS:1200,18000|SD:100.00,/sd/sign.nc>");
        g.feed("<Idle|MPos:0.000,0.000,0.000|FS:0,0>");
        assert_eq!((g.last.state.as_str(), g.last.progress, g.last.file.as_deref()), ("done", Some(100.0), Some("sign.nc")));
        assert_eq!(g.last.remaining_min, None);

        // stopped part-way = cancelled; the next job starts clean
        g.feed("<Run|MPos:0,0,0|FS:900,0|SD:40.5,/sd/box.nc>");
        assert_eq!(g.last.file.as_deref(), Some("box.nc"));
        g.feed("<Idle|MPos:0,0,0|FS:0,0>");
        assert_eq!(g.last.state, "cancelled");
        g.feed("<Run|MPos:0,0,0|FS:500,0>"); // a jog/MDI move: no SD field, no leftover file or %
        assert_eq!((g.last.progress, g.last.file.as_deref()), (None, None));

        assert!(!g.feed("[MSG:ERR: SD card not found]"));
        assert_eq!(g.last.error.as_deref(), Some("SD card not found"));
    }
}

