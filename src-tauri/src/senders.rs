//! CNC machines watched through the sender that runs them (gSender, CNCjs, Universal Gcode Sender,
//! OpenBuilds CONTROL, bCNC) instead of through a second connection to the controller.
//!
//! Most GRBL controllers (a USB port, an ESP32 Wi-Fi bridge such as Genmitsu's) take one client at a time:
//! while MakerMon holds the connection the sender can't send, and the other way round. Each sender here
//! already serves a remote UI for phones and tablets, and MakerMon reads that same feed. It only ever asks
//! to be added as a listener on a connection the sender already has open: it never opens a machine port,
//! never sends G-code and offers no controls for these machines (`lib.rs` refuses them).
//!
//! Protocols, from each project's public source:
//! - gSender (socket.io 4, remote mode): `list` → `serialport:list`, then `addclient <port>` for the port in use.
//!   A Wi-Fi / Ethernet machine is named by its IP and never shows as in use there (gSender looks it up by
//!   object, and empties its network list when a client connects), so the user can give that name; `addclient`
//!   on a port gSender doesn't have open does nothing. Joined once gSender sends the machine state.
//! - CNCjs (socket.io 2, JWT): `POST /api/signin`, then `attach <port>`; releases before `attach` existed get
//!   `open <port>`, sent only for a port the list says is open (CNCjs then just adds the listener).
//! - Both then push `controller:state`, `sender:status` (file, lines sent, time left) and `workflow:state`.
//! - OpenBuilds CONTROL (socket.io 4, port 3000): broadcasts `status` to every client. MakerMon sends nothing.
//! - UGS web pendant: `GET /api/v1/status/getStatus`. bCNC pendant: `GET /state`.

use std::{convert::Infallible, sync::Arc, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::{interval_at, sleep, timeout, Instant, MissedTickBehavior};
use tokio_tungstenite::{tungstenite::Message, MaybeTlsStream, WebSocketStream};

use crate::printers::{LineAt, Pause, Status, MIN_JOB};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum App {
    Gsender,
    Cncjs,
    Ugs,
    Openbuilds,
    Bcnc,
}

impl App {
    pub fn label(self) -> &'static str {
        match self {
            App::Gsender => "gSender",
            App::Cncjs => "CNCjs",
            App::Ugs => "UGS",
            App::Openbuilds => "OpenBuilds CONTROL",
            App::Bcnc => "bCNC",
        }
    }
    /// What to switch on when the sender can't be reached.
    fn how(self) -> &'static str {
        match self {
            App::Gsender => "turn on remote mode in gSender and use the address it shows",
            App::Cncjs => "start CNCjs with --allow-remote-access, or run MakerMon on the same PC",
            App::Ugs => "start the web pendant in UGS (port 8080 unless changed)",
            App::Openbuilds => "OpenBuilds CONTROL serves it on port 3000; allow that through the firewall",
            App::Bcnc => "start bCNC's web pendant with local-only turned off (port 8080 unless changed)",
        }
    }
}

/// Sender polled over HTTP (UGS, bCNC): pace while a job runs, and at rest. They're PCs, not ESP32s.
const HTTP_POLL: Duration = Duration::from_secs(1);
const HTTP_IDLE_POLL: Duration = Duration::from_secs(3);
/// Socket senders push often (OpenBuilds every 100 ms): position-only updates reach the UI at most this often.
const MINOR_EVERY: Duration = Duration::from_millis(500);
/// Until the sender's machine is joined, ask again this often (`list` only enumerates the PC's ports).
const RELIST: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(5);
/// While a job runs, look at its line counts this often (at most): a stalled sender may push nothing at all.
const STALL_CHECK: Duration = Duration::from_secs(5);
/// A sender says "paused" before it says why (the reason comes with its next `sender:status`): wait this long
/// for the reason, so the pause alert can carry it.
const HOLD_WAIT: Duration = Duration::from_millis(1500);

// ---------- what a sender reports, made uniform ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Running,
    Paused,
}

/// One reading from a sender.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Snap {
    /// The sender has the machine connected.
    pub connected: bool,
    /// GRBL machine state as the sender names it: Idle, Run, Hold, Door, Alarm, Jog, Home, Check, Sleep, or "".
    pub machine: String,
    /// The sender is running a file. None: no file job (jogging and console moves aren't jobs).
    pub job: Option<Job>,
    pub file: Option<String>,
    pub progress: Option<f64>,
    pub remaining_min: Option<f64>,
    pub pos: Option<String>,
    pub feed: Option<f64>,
    pub spindle: Option<f64>,
    /// CNCjs / gSender: lines of the file sent to the controller and acknowledged by it.
    pub lines: Option<Lines>,
    /// CNCjs / gSender: why the sender is holding the job, e.g. "error:2 (Bad number format)" or "M6 tool change".
    pub hold: Option<String>,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lines {
    pub sent: u64,
    pub received: u64,
    pub total: u64,
}

/// A sender can keep showing a job as running while its machine has stopped answering: a controller's Wi-Fi
/// module dropped out mid-job and gSender went on saying "running" with no error. Its line counts stop, though.
#[derive(Default)]
struct Stall {
    /// How long the counts may stand still. Zero: off.
    after: Duration,
    lines: Option<(u64, u64)>,
    since: Option<Instant>,
}

impl Stall {
    /// Where a running job stopped, once its sent and received counts have stood still for `after`. A paused
    /// job is meant to stand still, and one with every line acknowledged is only finishing its last moves.
    fn check(&mut self, running: bool, lines: Option<Lines>, now: Instant) -> Option<LineAt> {
        let Some(l) = lines.filter(|l| running && !self.after.is_zero() && l.received < l.total) else {
            (self.lines, self.since) = (None, None);
            return None;
        };
        let counts = Some((l.sent, l.received));
        if self.lines != counts {
            (self.lines, self.since) = (counts, Some(now));
        }
        self.since.filter(|&t| now - t >= self.after).map(|_| l.at())
    }
}

impl Lines {
    /// Where the job is: the last line the controller acknowledged.
    fn at(self) -> LineAt {
        LineAt { line: self.received, sent: self.sent, total: self.total }
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    None,
    /// Position, feed, spindle or time left.
    Minor,
    /// Online, state, file, progress or error: shown at once.
    Major,
}

/// Turns readings into a Status with the same job rules as the printers: printing → done / cancelled,
/// sticky until the next job.
pub struct Tracker {
    pub last: Status,
    since: Option<Instant>,
    /// Furthest progress of this job: a sender rewinds its counters when it stops, so the last reading may be 0.
    best: Option<f64>,
    stall: Stall,
}

impl Tracker {
    pub fn new(id: String, name: String) -> Self {
        Tracker { last: Status { id, name, ..Default::default() }, since: None, best: None, stall: Stall::default() }
    }

    /// fold + classify in one step; the watch loops do the two apart because they change `error` in between.
    #[cfg(test)]
    fn apply(&mut self, s: &Snap, now: Instant) -> Change {
        let old = self.last.clone();
        self.fold(s, now);
        classify(&old, &self.last)
    }

    fn fold(&mut self, s: &Snap, now: Instant) {
        let prev_state = self.last.state.clone();
        let prev = prev_state.as_str();
        let machine = s.machine.split(':').next().unwrap_or("").trim().to_lowercase();
        let state = match s.job {
            _ if machine == "alarm" => "alarm".to_string(),
            Some(Job::Running) => "printing".into(),
            Some(Job::Paused) => "paused".into(),
            None => match prev {
                "printing" | "paused" => match self.best {
                    // A file job knows how far it got: all of it is finished, anything less was stopped.
                    Some(p) => if p >= 99.5 { "done" } else { "cancelled" }.into(),
                    // bCNC reports no progress: like direct GRBL, a long enough run counts as finished.
                    None if prev == "printing" && self.since.is_some_and(|t| now - t >= MIN_JOB) => "done".into(),
                    None if prev == "paused" => "cancelled".into(),
                    None => "idle".into(),
                },
                "done" | "cancelled" if matches!(machine.as_str(), "idle" | "") => prev.to_string(),
                _ if machine.is_empty() => "idle".into(),
                _ => machine.clone(),
            },
        };
        let active = matches!(state.as_str(), "printing" | "paused");
        if active && !matches!(prev, "printing" | "paused") {
            (self.since, self.best) = (Some(now), None);
            (self.last.error, self.last.file, self.last.progress, self.last.remaining_min) = (None, None, None, None);
        }
        if active {
            if let Some(p) = s.progress {
                let p = p.clamp(0.0, 100.0);
                self.best = Some(self.best.map_or(p, |b| b.max(p)));
                self.last.progress = Some(p);
            }
            self.last.remaining_min = s.remaining_min;
            if s.file.is_some() {
                self.last.file = s.file.clone();
            }
        } else {
            self.since = None;
            self.last.remaining_min = None;
            self.last.progress = match state.as_str() {
                "done" => self.best.map(|_| 100.0),
                "cancelled" => self.best,
                _ => None,
            };
            if state == "idle" {
                self.best = None;
            }
        }
        if s.pos.is_some() {
            self.last.pos = s.pos.clone();
        }
        (self.last.feed, self.last.spindle) = (s.feed.or(self.last.feed), s.spindle.or(self.last.spindle));
        self.last.stalled = self.stall.check(state == "printing" && s.connected, s.lines, now);
        self.last.paused = (state == "paused" && (s.lines.is_some() || s.hold.is_some()))
            .then(|| Pause { at: s.lines.map(Lines::at), reason: s.hold.clone() });
        self.last.state = state;
        self.last.online = s.connected;
    }
}

/// What changed between two statuses, for how soon to show it.
pub fn classify(old: &Status, new: &Status) -> Change {
    let major = old.online != new.online
        || old.state != new.state
        || old.file != new.file
        || old.error != new.error
        || old.stalled != new.stalled
        || old.paused != new.paused
        || old.progress.map(f64::floor) != new.progress.map(f64::floor);
    if major {
        Change::Major
    } else if old != new {
        Change::Minor
    } else {
        Change::None
    }
}

/// Show now, or hold a position-only change until MINOR_EVERY has passed since the last one shown.
fn due(c: Change, shown: &mut Option<Instant>) -> bool {
    let go = c == Change::Major || (c == Change::Minor && shown.is_none_or(|t| t.elapsed() >= MINOR_EVERY));
    if go {
        *shown = Some(Instant::now());
    }
    go
}

// ---------- each sender's data → Snap ----------

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn pos3(x: &Value, y: &Value, z: &Value) -> Option<String> {
    Some(format!("X{:.3} Y{:.3} Z{:.3}", num(x)?, num(y)?, num(z)?))
}

fn basename(path: &str) -> Option<String> {
    path.rsplit(['/', '\\']).next().map(str::trim).filter(|f| !f.is_empty()).map(String::from)
}

/// CNCjs / gSender `controller:state` (Grbl or grblHAL): `{ status: { activeState, wpos: {x,y,z}, feedrate, spindle } }`.
pub fn controller_state(s: &mut Snap, state: &Value) {
    let st = &state["status"];
    if let Some(a) = st["activeState"].as_str() {
        s.machine = a.to_string();
    }
    let w = &st["wpos"];
    s.pos = pos3(&w["x"], &w["y"], &w["z"]).or(s.pos.take());
    s.feed = num(&st["feedrate"]).or(s.feed);
    s.spindle = num(&st["spindle"]).or(s.spindle);
}

/// CNCjs / gSender `sender:status`: `{ name, total, sent, received, remainingTime (ms) }`.
pub fn sender_status(s: &mut Snap, v: &Value) {
    s.file = v["name"].as_str().and_then(basename);
    let (total, done) = (num(&v["total"]).unwrap_or(0.0), num(&v["received"]).unwrap_or(0.0));
    s.progress = (total > 0.0).then(|| done / total * 100.0);
    s.remaining_min = num(&v["remainingTime"]).filter(|&ms| ms > 0.0 && done < total).map(|ms| ms / 60_000.0);
    let count = |k: &str| num(&v[k]).map(|n| n.max(0.0) as u64);
    s.lines = match (count("sent"), count("received"), count("total")) {
        (Some(sent), Some(received), Some(total)) => Some(Lines { sent, received, total }),
        _ => None,
    };
    // `holdReason`: `{ err: "error:2 (Bad number format)" }` for a controller error, `{ data: "M6" }` for a program pause.
    let r = &v["holdReason"];
    s.hold = (v["hold"] == true).then(|| r["err"].as_str().or(r["data"].as_str()).or(r.as_str())).flatten().map(|h| {
        match h.trim() {
            "M0" | "M00" => "M0 program pause",
            "M1" | "M01" => "M1 optional stop",
            "M6" | "M06" => "M6 tool change",
            h => h,
        }
        .to_string()
    });
}

/// CNCjs / gSender `workflow:state`: idle | running | paused.
pub fn workflow_state(s: &mut Snap, w: &str) {
    s.job = match w {
        "running" => Some(Job::Running),
        "paused" => Some(Job::Paused),
        _ => None,
    };
}

/// UGS `GET /api/v1/status/getStatus`.
pub fn ugs(v: &Value) -> Snap {
    let state = v["state"].as_str().unwrap_or("UNKNOWN");
    let (rows, done) = (num(&v["rowCount"]).unwrap_or(0.0), num(&v["completedRowCount"]).unwrap_or(0.0));
    // A loaded file isn't a job: only once rows are going out (a console move also shows RUN).
    let sending = rows > 0.0 && (done > 0.0 || num(&v["sendDuration"]).unwrap_or(0.0) > 0.0);
    let w = &v["workCoord"];
    Snap {
        connected: !matches!(state, "DISCONNECTED" | "CONNECTING" | "UNKNOWN"),
        machine: state.to_string(),
        job: match state {
            "RUN" if sending => Some(Job::Running),
            "HOLD" | "DOOR" | "TOOL" if sending => Some(Job::Paused),
            _ => None,
        },
        file: v["fileName"].as_str().and_then(basename),
        progress: (rows > 0.0).then(|| done / rows * 100.0),
        remaining_min: num(&v["sendRemainingDuration"]).filter(|&ms| ms > 0.0).map(|ms| ms / 60_000.0),
        pos: pos3(&w["x"], &w["y"], &w["z"]),
        feed: num(&v["feedSpeed"]),
        spindle: num(&v["spindleSpeed"]),
        lines: None,
        hold: None,
    }
}

/// bCNC pendant `GET /state`: `{ state, wx, wy, wz }`. No file or progress.
pub fn bcnc(v: &Value) -> Snap {
    let state = v["state"].as_str().unwrap_or("").to_string();
    let raw = state.split(':').next().unwrap_or("").trim().to_string();
    Snap {
        connected: !(raw.is_empty() || raw.to_lowercase().starts_with("not connected")),
        job: match raw.as_str() {
            "Run" => Some(Job::Running),
            "Hold" => Some(Job::Paused),
            _ => None,
        },
        machine: raw,
        pos: pos3(&v["wx"], &v["wy"], &v["wz"]),
        ..Default::default()
    }
}

/// OpenBuilds CONTROL `status`. `total`: the most lines queued since the job started (it sends only what's left).
pub fn openbuilds(v: &Value, total: &mut f64) -> Snap {
    // 0 not connected, 1 opening, 2 connected, 3 playing, 4 paused, 5 alarm, 6 firmware upgrade
    let conn = num(&v["comms"]["connectionStatus"]).unwrap_or(0.0) as u8;
    let run = v["comms"]["runStatus"].as_str().unwrap_or("");
    let raw = run.split(':').next().unwrap_or("");
    let grbl = ["Idle", "Run", "Hold", "Door", "Alarm", "Jog", "Home", "Check", "Sleep"];
    let job = match conn {
        3 => Some(Job::Running),
        4 => Some(Job::Paused),
        _ => None,
    };
    let left = num(&v["comms"]["queue"]).unwrap_or(0.0);
    if job.is_some() {
        *total = total.max(left);
    } else {
        *total = 0.0;
    }
    let w = &v["machine"]["position"]["work"];
    let o = &v["machine"]["overrides"];
    Snap {
        connected: matches!(conn, 2..=5),
        machine: if conn == 5 { "Alarm".into() } else if grbl.contains(&raw) { raw.into() } else { String::new() },
        job,
        progress: (job.is_some() && *total > 0.0).then(|| (*total - left) / *total * 100.0),
        pos: pos3(&w["x"], &w["y"], &w["z"]),
        feed: num(&o["realFeed"]),
        spindle: num(&o["realSpindle"]),
        ..Default::default()
    }
}

// ---------- minimal Socket.IO client ----------

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, PartialEq)]
pub enum Packet {
    Open(Value),
    Ping,
    Pong,
    Connect,
    ConnectError(String),
    Disconnect,
    Event(String, Vec<Value>),
    Ack(u64, Vec<Value>),
    Other,
}

/// One Engine.IO text packet. Same framing in Engine.IO 3 and 4 over a WebSocket: one packet per frame.
pub fn parse(text: &str) -> Packet {
    let mut c = text.chars();
    match c.next() {
        Some('0') => Packet::Open(serde_json::from_str(c.as_str()).unwrap_or(Value::Null)),
        Some('2') => Packet::Ping,
        Some('3') => Packet::Pong,
        Some('4') => {
            let rest = c.as_str();
            let (kind, mut body) = (rest.chars().next(), rest.get(1..).unwrap_or(""));
            if body.starts_with('/') {
                body = body.split_once(',').map_or("", |(_, b)| b); // "/namespace," (only "/" is used here)
            }
            let digits = body.len() - body.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let (id, json) = (body[..digits].parse::<u64>().ok(), &body[digits..]);
            let args = || serde_json::from_str::<Vec<Value>>(json).unwrap_or_default();
            match kind {
                Some('0') => Packet::Connect,
                Some('1') => Packet::Disconnect,
                Some('2') => {
                    let mut a = args();
                    if a.is_empty() || !a[0].is_string() {
                        return Packet::Other;
                    }
                    let name = a.remove(0).as_str().unwrap_or_default().to_string();
                    Packet::Event(name, a)
                }
                Some('3') => id.map_or(Packet::Other, |id| Packet::Ack(id, args())),
                Some('4') => {
                    let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
                    Packet::ConnectError(v["message"].as_str().or(v.as_str()).unwrap_or("refused").to_string())
                }
                _ => Packet::Other,
            }
        }
        _ => Packet::Other,
    }
}

pub fn event(name: &str, args: &[Value], ack: Option<u64>) -> String {
    let mut a = vec![json!(name)];
    a.extend_from_slice(args);
    format!("42{}{}", ack.map(|i| i.to_string()).unwrap_or_default(), Value::Array(a))
}

struct Sio {
    ws: Ws,
    /// Engine.IO 3 (socket.io 2): the client sends the pings. In 4 the server does and the client answers.
    v3: bool,
    ping_every: Duration,
}

impl Sio {
    async fn connect(base: &reqwest::Url, v3: bool, token: Option<&str>) -> Result<Sio, String> {
        let mut u = base.clone();
        u.set_scheme("ws").map_err(|_| "the address must start with http://")?;
        u.set_path("/socket.io/");
        u.set_query(None);
        u.query_pairs_mut().append_pair("EIO", if v3 { "3" } else { "4" }).append_pair("transport", "websocket");
        if let Some(t) = token {
            u.query_pairs_mut().append_pair("token", t);
        }
        let (ws, _) = timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(u.as_str()))
            .await
            .map_err(|_| "connection timed out".to_string())?
            .map_err(|e| e.to_string())?;
        let mut io = Sio { ws, v3, ping_every: Duration::from_secs(25) };
        let wait = Duration::from_secs(10);
        let Packet::Open(o) = timeout(wait, io.next()).await.map_err(|_| "no socket.io handshake")?? else {
            return Err("not a socket.io server".into());
        };
        io.ping_every = Duration::from_millis(o["pingInterval"].as_u64().unwrap_or(25_000).clamp(1_000, 60_000));
        if !v3 {
            io.send("40").await?; // socket.io 4 waits for the client to join the default namespace
        }
        match timeout(wait, io.next()).await.map_err(|_| "socket.io didn't accept the connection")?? {
            Packet::Connect => Ok(io),
            Packet::ConnectError(e) => Err(format!("refused: {e}")),
            p => Err(format!("unexpected socket.io reply {p:?}")),
        }
    }

    async fn send(&mut self, text: &str) -> Result<(), String> {
        self.ws.send(Message::text(text)).await.map_err(|e| e.to_string())
    }

    async fn emit(&mut self, name: &str, args: &[Value], ack: Option<u64>) -> Result<(), String> {
        self.send(&event(name, args, ack)).await
    }

    /// Next packet worth handling; answers Engine.IO 4 pings on the way.
    async fn next(&mut self) -> Result<Packet, String> {
        loop {
            let m = self.ws.next().await.ok_or("connection closed")?.map_err(|e| e.to_string())?;
            let Message::Text(t) = m else {
                if let Message::Close(_) = m {
                    return Err("connection closed".into());
                }
                continue;
            };
            match parse(t.as_str()) {
                Packet::Ping if !self.v3 => self.send("3").await?,
                Packet::Pong | Packet::Ping | Packet::Other => {}
                p => return Ok(p),
            }
        }
    }
}

/// A CNCjs user name and password, for a CNCjs that has users set up.
pub type Login = Option<(String, String)>;

/// Where to watch a machine: its sender, and how to find the machine in it.
pub struct Target {
    pub app: App,
    pub url: String,
    pub login: Login,
    /// The machine's port as the sender names it (gSender: the controller's IP for Wi-Fi / Ethernet, or COM3),
    /// for when the sender's port list doesn't show it.
    pub machine: Option<String>,
    /// Flag a running job whose line counts stand still this long (`Status::stalled`). Zero: off. Asked each
    /// time, so a changed setting applies without rejoining the sender mid-job.
    pub stall: Arc<dyn Fn() -> Duration + Send + Sync>,
}

async fn cncjs_token(http: &reqwest::Client, base: &reqwest::Url, login: &Login) -> Result<String, String> {
    let body = match login {
        Some((user, pass)) => json!({ "name": user, "password": pass }),
        None => json!({}),
    };
    let url = base.join("/api/signin").map_err(|e| e.to_string())?;
    let r = http.post(url).json(&body).timeout(Duration::from_secs(10)).send().await.map_err(|e| e.to_string())?;
    if r.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err("CNCjs sign-in failed: check the user name and password".into());
    }
    let v: Value = r.error_for_status().map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
    v["token"].as_str().map(String::from).ok_or_else(|| "CNCjs sent no token".into())
}

/// Pick the port the sender has open, from every list it sends (gSender: recognized, other and network ports).
/// Network controllers may be marked with an object, serial ones with true.
pub fn port_in_use(lists: &[Value]) -> Option<String> {
    lists.iter().filter_map(Value::as_array).flatten().find_map(|p| {
        let used = match &p["inuse"] {
            Value::Bool(b) => *b,
            Value::Null => false,
            Value::Object(_) => true,
            v => v.as_str().is_some_and(|s| !s.is_empty()),
        };
        used.then(|| p["port"].as_str().map(String::from)).flatten()
    })
}

enum Joining {
    No,
    /// CNCjs: waiting for the ack of `attach` (or of `open`, its fallback on older releases).
    Ack { id: u64, port: String, until: Instant, fallback: bool },
}

async fn watch_socket(target: &Target, http: &reqwest::Client, base: &reqwest::Url, t: &mut Tracker, on: &impl Fn(Status)) -> Result<Infallible, String> {
    let app = target.app;
    let token = match app {
        App::Cncjs => Some(cncjs_token(http, base, &target.login).await?),
        _ => None,
    };
    let mut io = Sio::connect(base, app == App::Cncjs, token.as_deref()).await?;
    let listener = app != App::Openbuilds; // OpenBuilds broadcasts to everyone: nothing to ask for
    let mut snap = Snap::default();
    // interval() fires at once; these should first fire one period from now.
    let (mut ping, mut relist) = (interval_at(Instant::now() + io.ping_every, io.ping_every), interval_at(Instant::now() + RELIST, RELIST));
    let (mut joining, mut ack_id, mut total) = (Joining::No, 0u64, 0.0);
    let (mut shown, v3) = (None, io.v3);
    // Waiting for a pause's reason (HOLD_WAIT), and owing the UI that pause once it's known or the wait is over.
    let (mut settle, mut owed, mut shown_paused): (Option<Instant>, bool, bool) = (None, false, false);
    // Only a clock: it reads no socket and sends nothing, so a silent sender still gets its job looked at.
    let stall_every = match (target.stall)() {
        d if d.is_zero() => STALL_CHECK,
        d => d.min(STALL_CHECK),
    };
    let mut stall_check = interval_at(Instant::now() + stall_every, stall_every);
    stall_check.set_missed_tick_behavior(MissedTickBehavior::Delay); // idle between jobs: no burst of old ticks after
    let no_machine = match (&target.machine, app) {
        (Some(m), _) => format!("{} is running but has no machine connected at {m}", app.label()),
        (None, App::Gsender) => "gSender is running but shows no machine connected. If it connects to the machine over \
            Wi-Fi or Ethernet, edit this machine in MakerMon and enter the controller's IP as the machine"
            .into(),
        (None, _) => format!("{} is running but has no machine connected", app.label()),
    };
    t.last.error = listener.then(|| no_machine.clone());
    if listener {
        io.emit("list", &[], None).await?;
    }
    on(t.last.clone());
    loop {
        let before = t.last.clone();
        let deadline = match &joining {
            Joining::Ack { until, .. } => *until,
            Joining::No => Instant::now() + Duration::from_secs(3600),
        };
        tokio::select! {
            _ = ping.tick(), if v3 => io.send("2").await?,
            _ = stall_check.tick(), if snap.lines.is_some() && snap.job == Some(Job::Running) => {}
            _ = tokio::time::sleep_until(settle.unwrap_or_else(Instant::now)), if settle.is_some() => {}
            _ = relist.tick(), if listener && !snap.connected && matches!(joining, Joining::No) => io.emit("list", &[], None).await?,
            _ = tokio::time::sleep_until(deadline), if matches!(joining, Joining::Ack { .. }) => {
                let Joining::Ack { port, fallback, .. } = std::mem::replace(&mut joining, Joining::No) else { unreachable!() };
                if fallback {
                    return Err("CNCjs didn't add MakerMon as a listener".into());
                }
                // No ack: a CNCjs release without `attach`. `open` on a port it already has open only adds the
                // listener, so ask once more whether it's open; the list reply sends `open` (see below).
                joining = Joining::Ack { id: u64::MAX, port, until: Instant::now() + Duration::from_secs(5), fallback: true };
                io.emit("list", &[], None).await?;
            }
            p = io.next() => match p? {
                Packet::Disconnect => return Err(format!("{} closed the connection", app.label())),
                Packet::Ack(id, args) => {
                    if let Joining::Ack { id: want, .. } = joining
                        && id == want
                    {
                        joining = Joining::No;
                        match args.first() {
                            Some(Value::Null) | None => (snap.connected, t.last.error) = (true, None),
                            Some(e) => t.last.error = Some(format!("CNCjs: {}", e["message"].as_str().or(e.as_str()).unwrap_or("couldn't attach"))),
                        }
                    }
                }
                Packet::Event(name, args) => {
                    let a0 = args.first().cloned().unwrap_or(Value::Null);
                    match name.as_str() {
                        "serialport:list" if listener => {
                            let found = port_in_use(&args).or_else(|| if app == App::Gsender { target.machine.clone() } else { None });
                            let reopen = matches!(&joining, Joining::Ack { id: u64::MAX, fallback: true, .. });
                            match found {
                                None => (snap.connected, t.last.error) = (false, Some(no_machine.clone())),
                                Some(port) if reopen => {
                                    if let Joining::Ack { id, port: want, .. } = &mut joining
                                        && port == *want
                                    {
                                        ack_id += 1;
                                        *id = ack_id;
                                        io.emit("open", &[json!(port), json!({})], Some(ack_id)).await?;
                                    }
                                }
                                Some(port) if matches!(joining, Joining::No) && !snap.connected => match app {
                                    // Joined when the machine state comes back; until then this repeats every RELIST
                                    // (gSender keeps one listener per socket, and ignores a port it doesn't have open).
                                    App::Gsender => io.emit("addclient", &[json!(port)], None).await?,
                                    _ => {
                                        ack_id += 1;
                                        io.emit("attach", &[json!(port)], Some(ack_id)).await?;
                                        joining = Joining::Ack { id: ack_id, port, until: Instant::now() + Duration::from_secs(3), fallback: false };
                                    }
                                },
                                Some(_) => {}
                            }
                        }
                        "serialport:open" | "serialport:change" if listener && !snap.connected => io.emit("list", &[], None).await?,
                        "serialport:close" if listener => {
                            (snap.connected, snap.job) = (false, None);
                            t.last.error = Some(no_machine.clone());
                        }
                        "controller:state" => {
                            controller_state(&mut snap, args.get(1).unwrap_or(&Value::Null));
                            if listener && !snap.connected && matches!(joining, Joining::No) {
                                (snap.connected, t.last.error) = (true, None); // the sender sends it only to listeners
                            }
                        }
                        "sender:status" => sender_status(&mut snap, &a0),
                        "workflow:state" => workflow_state(&mut snap, a0.as_str().unwrap_or("")),
                        "status" if app == App::Openbuilds => snap = openbuilds(&a0, &mut total),
                        _ => continue,
                    }
                }
                _ => continue,
            }
        }
        t.stall.after = (target.stall)();
        let now = Instant::now();
        t.fold(&snap, now);
        let unexplained = t.last.paused.as_ref().is_some_and(|p| p.reason.is_none());
        match settle {
            None if unexplained && !shown_paused && !owed => {
                (settle, owed) = (Some(now + HOLD_WAIT), true);
                continue;
            }
            Some(until) if unexplained && now < until => continue,
            _ => settle = None,
        }
        let go = if std::mem::take(&mut owed) { due(Change::Major, &mut shown) } else { due(classify(&before, &t.last), &mut shown) };
        if go {
            shown_paused = t.last.paused.is_some();
            on(t.last.clone());
        }
    }
}

async fn watch_http(app: App, http: &reqwest::Client, base: &reqwest::Url, t: &mut Tracker, on: &impl Fn(Status)) -> Result<Infallible, String> {
    let url = base.join(if app == App::Ugs { "/api/v1/status/getStatus" } else { "/state" }).map_err(|e| e.to_string())?;
    let mut shown = None;
    loop {
        let before = t.last.clone();
        let r = http.get(url.clone()).timeout(Duration::from_secs(5)).send().await.and_then(|r| r.error_for_status());
        let v: Value = r.map_err(|e| e.to_string())?.json().await.map_err(|e| format!("not a {} pendant: {e}", app.label()))?;
        let snap = if app == App::Ugs { ugs(&v) } else { bcnc(&v) };
        t.last.error = (!snap.connected).then(|| format!("{} is running but has no machine connected", app.label()));
        t.fold(&snap, Instant::now());
        if due(classify(&before, &t.last), &mut shown) {
            on(t.last.clone());
        }
        sleep(if snap.job.is_some() { HTTP_POLL } else { HTTP_IDLE_POLL }).await;
    }
}

/// Watch a machine through its sender until the task is aborted.
pub async fn watch(id: String, name: String, target: Target, http: reqwest::Client, on: impl Fn(Status)) {
    let (app, url) = (target.app, &target.url);
    let mut t = Tracker::new(id, name);
    loop {
        let res = match reqwest::Url::parse(url) {
            Err(_) => Err("the address must be a full http:// URL".to_string()),
            Ok(base) => match app {
                App::Ugs | App::Bcnc => watch_http(app, &http, &base, &mut t, &on).await,
                _ => watch_socket(&target, &http, &base, &mut t, &on).await,
            },
        };
        let Err(e) = res;
        (t.last.online, t.last.stalled, t.last.paused) = (false, None, None); // the error below says more
        t.last.error = Some(if e.contains("no machine") || e.starts_with("CNCjs") {
            e
        } else {
            format!("can't reach {} at {url} ({e}): {}", app.label(), app.how())
        });
        on(t.last.clone());
        sleep(RETRY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    fn snap(job: Option<Job>, progress: Option<f64>) -> Snap {
        Snap { connected: true, machine: if job.is_some() { "Run" } else { "Idle" }.into(), job, progress, ..Default::default() }
    }

    #[test]
    fn packets() {
        assert_eq!(parse(r#"0{"sid":"a","pingInterval":25000}"#), Packet::Open(json!({"sid":"a","pingInterval":25000})));
        assert_eq!(parse("2"), Packet::Ping);
        assert_eq!(parse("40"), Packet::Connect);
        assert_eq!(parse(r#"40{"sid":"x"}"#), Packet::Connect);
        assert_eq!(parse(r#"42["workflow:state","running"]"#), Packet::Event("workflow:state".into(), vec![json!("running")]));
        assert_eq!(parse(r#"42/,["status",{}]"#), Packet::Event("status".into(), vec![json!({})]));
        assert_eq!(parse("437[null]"), Packet::Ack(7, vec![Value::Null]));
        assert_eq!(parse(r#"44{"message":"jwt expired"}"#), Packet::ConnectError("jwt expired".into()));
        assert_eq!(parse(r#"44"Not authorized""#), Packet::ConnectError("Not authorized".into()));
        assert_eq!(event("addclient", &[json!("COM3")], None), r#"42["addclient","COM3"]"#);
        assert_eq!(event("attach", &[json!("/dev/ttyUSB0")], Some(3)), r#"423["attach","/dev/ttyUSB0"]"#);
    }

    #[test]
    fn picks_the_open_port() {
        let l = json!([{"port":"COM1","inuse":false},{"port":"COM4","inuse":true}]);
        assert_eq!(port_in_use(&[l]).as_deref(), Some("COM4"));
        assert_eq!(port_in_use(&[json!([]), json!([]), json!([{"port":"10.1.0.217","inuse":{"type":"ethernet"}}])]).as_deref(), Some("10.1.0.217"));
        // gSender's 2nd list: ports it doesn't recognize, such as a CH340 clone board
        assert_eq!(port_in_use(&[json!([]), json!([{"port":"COM7","inuse":true}]), json!([])]).as_deref(), Some("COM7"));
        assert_eq!(port_in_use(&[json!([{"port":"COM1","inuse":false}])]), None);
    }

    #[test]
    fn cncjs_and_gsender_fields() {
        let mut s = Snap::default();
        controller_state(&mut s, &json!({"status":{"activeState":"Run","wpos":{"x":"1.000","y":"2.5","z":"-3"},"feedrate":800,"spindle":"12000"}}));
        sender_status(&mut s, &json!({"name":"C:\\jobs\\Pedal0Flute.nc","total":200,"sent":53,"received":50,"remainingTime":120000}));
        workflow_state(&mut s, "running");
        assert_eq!((s.machine.as_str(), s.pos.as_deref(), s.feed, s.spindle), ("Run", Some("X1.000 Y2.500 Z-3.000"), Some(800.0), Some(12000.0)));
        assert_eq!((s.file.as_deref(), s.progress, s.remaining_min, s.job), (Some("Pedal0Flute.nc"), Some(25.0), Some(2.0), Some(Job::Running)));
        assert_eq!((s.lines, s.hold.as_deref()), (Some(Lines { sent: 53, received: 50, total: 200 }), None));
        sender_status(&mut s, &json!({"total":200,"sent":53,"received":50,"hold":true,"holdReason":{"err":"error:2 (Bad number format)"}}));
        assert_eq!(s.hold.as_deref(), Some("error:2 (Bad number format)"));
        sender_status(&mut s, &json!({"total":200,"hold":true,"holdReason":{"data":"M6"}}));
        assert_eq!(s.hold.as_deref(), Some("M6 tool change"));
        sender_status(&mut s, &json!({"total":200,"hold":false,"holdReason":null}));
        assert_eq!(s.hold, None);
    }

    #[test]
    fn ugs_bcnc_openbuilds_fields() {
        let u = ugs(&json!({"state":"RUN","rowCount":400,"completedRowCount":100,"fileName":"/home/a/part.nc","sendDuration":5000,"sendRemainingDuration":60000,"workCoord":{"x":1,"y":2,"z":3},"feedSpeed":500.0,"spindleSpeed":0.0}));
        assert_eq!((u.connected, u.job, u.progress, u.remaining_min, u.file.as_deref()), (true, Some(Job::Running), Some(25.0), Some(1.0), Some("part.nc")));
        let loaded = ugs(&json!({"state":"RUN","rowCount":400,"completedRowCount":0,"sendDuration":0})); // console move, file loaded
        assert_eq!(loaded.job, None);
        assert!(!ugs(&json!({"state":"DISCONNECTED"})).connected);

        let b = bcnc(&json!({"state":"Hold:0","wx":1.0,"wy":2.0,"wz":3.0}));
        assert_eq!((b.connected, b.job, b.machine.as_str()), (true, Some(Job::Paused), "Hold"));
        assert!(!bcnc(&json!({"state":"Not connected"})).connected);

        let mut total = 0.0;
        let st = |c: u8, q: u32| json!({"comms":{"connectionStatus":c,"runStatus":"Run","queue":q},"machine":{"position":{"work":{"x":0,"y":0,"z":1}},"overrides":{"realFeed":900,"realSpindle":0}}});
        let o = openbuilds(&st(3, 300), &mut total);
        assert_eq!((o.job, o.progress), (Some(Job::Running), Some(0.0)));
        let o = openbuilds(&st(3, 75), &mut total);
        assert_eq!(o.progress, Some(75.0));
        let o = openbuilds(&st(2, 0), &mut total);
        assert_eq!((o.connected, o.job, total), (true, None, 0.0));
        assert!(!openbuilds(&st(0, 0), &mut total).connected);
    }

    #[test]
    fn job_lifecycle() {
        let t0 = Instant::now();
        let mut t = Tracker::new("m".into(), "3030".into());
        t.apply(&snap(None, None), t0);
        assert_eq!(t.last.state, "idle");
        assert_eq!(t.apply(&snap(Some(Job::Running), Some(40.0)), t0), Change::Major);
        assert_eq!(t.last.state, "printing");
        t.apply(&snap(Some(Job::Running), Some(100.0)), t0);
        t.apply(&snap(None, Some(0.0)), t0); // the sender rewinds its counters as it stops
        assert_eq!((t.last.state.as_str(), t.last.progress), ("done", Some(100.0)));
        t.apply(&snap(None, None), t0);
        assert_eq!(t.last.state, "done"); // sticky until the next job

        t.apply(&snap(Some(Job::Running), Some(10.0)), t0);
        t.apply(&snap(Some(Job::Paused), Some(30.0)), t0);
        assert_eq!(t.last.state, "paused");
        t.apply(&snap(None, Some(0.0)), t0);
        assert_eq!(t.last.state, "cancelled");

        // bCNC: no progress, so a long run finishes and a short one was just a move.
        t.apply(&snap(Some(Job::Running), None), t0);
        t.apply(&snap(None, None), t0 + MIN_JOB);
        assert_eq!(t.last.state, "done");
        t.apply(&snap(Some(Job::Running), None), t0);
        t.apply(&snap(None, None), t0 + Duration::from_secs(2));
        assert_eq!(t.last.state, "idle");

        let mut alarm = snap(Some(Job::Running), Some(50.0));
        alarm.machine = "Alarm".into();
        t.apply(&snap(Some(Job::Running), Some(20.0)), t0);
        t.apply(&alarm, t0);
        assert_eq!(t.last.state, "alarm");
    }

    #[test]
    fn position_only_changes_are_minor() {
        let mut t = Tracker::new("m".into(), "3030".into());
        let mut s = snap(Some(Job::Running), Some(10.0));
        t.apply(&s, Instant::now());
        s.pos = Some("X1.000 Y0.000 Z0.000".into());
        assert_eq!(t.apply(&s, Instant::now()), Change::Minor);
        assert_eq!(t.apply(&s, Instant::now()), Change::None);
    }

    #[test]
    fn still_line_counts_are_a_stall() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let lines = |job, sent, received, total| Snap { lines: Some(Lines { sent, received, total }), ..snap(job, Some(received as f64)) };
        let run = |sent, received| lines(Some(Job::Running), sent, received, 100);
        let mut t = Tracker::new("m".into(), "3030".into());
        t.stall.after = Duration::from_secs(60);

        t.apply(&run(45, 40), at(0));
        t.apply(&run(45, 40), at(59));
        assert_eq!(t.last.stalled, None);
        assert_eq!(t.apply(&run(45, 40), at(60)), Change::Major);
        assert_eq!(t.last.stalled, Some(LineAt { line: 40, sent: 45, total: 100 })); // stopped after line 40
        // Either count moving clears it: a line sent, or one acknowledged.
        assert_eq!(t.apply(&run(46, 40), at(61)), Change::Major);
        assert_eq!(t.last.stalled, None);
        t.apply(&run(46, 40), at(121));
        assert!(t.last.stalled.is_some());
        t.apply(&run(46, 41), at(122));
        assert_eq!(t.last.stalled, None);
        // The job ending clears it.
        t.apply(&run(46, 41), at(200));
        assert!(t.last.stalled.is_some());
        t.apply(&lines(None, 46, 41, 100), at(201));
        assert_eq!((t.last.state.as_str(), t.last.stalled), ("cancelled", None));

        // A paused job stands still on purpose, and says where it is.
        t.apply(&lines(Some(Job::Paused), 46, 41, 100), at(300));
        t.apply(&lines(Some(Job::Paused), 46, 41, 100), at(900));
        assert_eq!(t.last.stalled, None);
        assert_eq!(t.last.paused, Some(Pause { at: Some(LineAt { line: 41, sent: 46, total: 100 }), reason: None }));
        // Every line acknowledged: the controller is only finishing its last moves.
        t.apply(&run(100, 100), at(1000));
        assert_eq!(t.last.paused, None); // resumed
        t.apply(&run(100, 100), at(2000));
        assert_eq!(t.last.stalled, None);
        // The sender losing the machine is its own error, not a stall.
        t.apply(&run(50, 45), at(3000));
        t.apply(&Snap { connected: false, ..run(50, 45) }, at(4000));
        assert_eq!(t.last.stalled, None);
        // Off.
        t.stall.after = Duration::ZERO;
        t.apply(&run(60, 55), at(5000));
        t.apply(&run(60, 55), at(9000));
        assert_eq!(t.last.stalled, None);
    }

    /// A fake gSender in remote mode with `open` connected: MakerMon may only ask for the port list and to be
    /// added as a client. Like the real one, it answers `addclient` only for the port it has open.
    async fn fake_gsender(list: &'static str, open: &'static str, machine: Option<&str>) -> (Vec<String>, Status) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut ws = accept_async(s).await.unwrap();
            let mut got = vec![];
            ws.send(Message::text(r#"0{"sid":"s","pingInterval":25000,"pingTimeout":60000}"#)).await.unwrap();
            while let Some(Ok(Message::Text(m))) = ws.next().await {
                let m = m.to_string();
                got.push(m.clone());
                match parse(&m) {
                    Packet::Connect => ws.send(Message::text(r#"40{"sid":"x"}"#)).await.unwrap(),
                    Packet::Event(n, _) if n == "list" => ws.send(Message::text(format!(r#"42["serialport:list",{list}]"#))).await.unwrap(),
                    Packet::Event(n, a) if n == "addclient" && a[0] == open => {
                        for e in [
                            r#"42["controller:state","Grbl",{"status":{"activeState":"Run","wpos":{"x":"1","y":"2","z":"3"}}}]"#,
                            r#"42["sender:status",{"name":"part.nc","total":100,"received":40,"remainingTime":60000}]"#,
                            r#"42["workflow:state","running"]"#,
                        ] {
                            ws.send(Message::text(e)).await.unwrap();
                        }
                        ws.send(Message::text("2")).await.unwrap(); // server ping: expects "3"
                    }
                    _ if m == "3" => return (got, ws), // keep the socket open while the test reads the status
                    _ => {}
                }
            }
            panic!("client went away");
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let target = Target { app: App::Gsender, url: format!("http://127.0.0.1:{port}"), login: None, machine: machine.map(Into::into), stall: Arc::new(|| Duration::ZERO) };
        let task = tokio::spawn(watch("g".into(), "3030".into(), target, reqwest::Client::new(), move |s| { let _ = tx.send(s); }));
        let (got, _ws) = timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        let mut last = None;
        while let Ok(Some(s)) = timeout(Duration::from_millis(200), rx.recv()).await {
            last = Some(s);
        }
        task.abort();
        (got, last.unwrap())
    }

    fn joined(s: &Status) {
        assert_eq!((s.online, s.state.as_str(), s.file.as_deref(), s.progress, s.pos.as_deref(), s.error.as_deref()),
            (true, "printing", Some("part.nc"), Some(40.0), Some("X1.000 Y2.000 Z3.000"), None));
    }

    #[tokio::test]
    async fn gsender_listens_without_sending_commands() {
        // USB machine: gSender's three lists (recognized, other, network ports)
        let (got, s) = fake_gsender(r#"[{"port":"COM1","inuse":false},{"port":"COM4","inuse":true}],[],[]"#, "COM4", None).await;
        assert_eq!(got, ["40", r#"42["list"]"#, r#"42["addclient","COM4"]"#, "3"]);
        joined(&s);
    }

    /// The reported bug: a Wi-Fi machine (Genmitsu) is in none of gSender's lists, so it read "no machine".
    #[tokio::test]
    async fn gsender_wifi_machine_joins_by_its_ip() {
        let (got, s) = fake_gsender("[],[],[]", "10.1.0.217", Some("10.1.0.217")).await;
        assert_eq!(got, ["40", r#"42["list"]"#, r#"42["addclient","10.1.0.217"]"#, "3"]);
        joined(&s);
    }

    /// The reported stall: the controller's Wi-Fi module stops answering mid-job, and gSender goes quiet while it
    /// still shows the job running. MakerMon flags it on its own clock, without asking gSender anything.
    #[tokio::test]
    async fn gsender_going_quiet_mid_job_is_a_stall() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut ws = accept_async(s).await.unwrap();
            let mut got = vec![];
            ws.send(Message::text(r#"0{"sid":"s","pingInterval":25000,"pingTimeout":60000}"#)).await.unwrap();
            while let Some(Ok(Message::Text(m))) = ws.next().await {
                let m = m.to_string();
                got.push(m.clone());
                match parse(&m) {
                    Packet::Connect => ws.send(Message::text(r#"40{"sid":"x"}"#)).await.unwrap(),
                    Packet::Event(n, _) if n == "list" => ws.send(Message::text(r#"42["serialport:list",[],[],[]]"#)).await.unwrap(),
                    Packet::Event(n, _) if n == "addclient" => {
                        for e in [
                            r#"42["controller:state","Grbl",{"status":{"activeState":"Run"}}]"#,
                            r#"42["sender:status",{"name":"part.nc","total":100,"sent":45,"received":40}]"#,
                            r#"42["workflow:state","running"]"#,
                        ] {
                            ws.send(Message::text(e)).await.unwrap();
                        }
                        sleep(Duration::from_millis(1000)).await; // silence, five times the stall time
                        ws.send(Message::text(r#"42["sender:status",{"name":"part.nc","total":100,"sent":46,"received":41}]"#)).await.unwrap();
                        sleep(Duration::from_millis(1000)).await; // and quiet again
                        ws.send(Message::text(r#"42["workflow:state","idle"]"#)).await.unwrap(); // stopped in gSender
                        return (got, ws);
                    }
                    _ => {}
                }
            }
            panic!("client went away");
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let target = Target { app: App::Gsender, url: format!("http://127.0.0.1:{port}"), login: None, machine: Some("10.1.0.217".into()), stall: Arc::new(|| Duration::from_millis(200)) };
        let task = tokio::spawn(watch("g".into(), "3030".into(), target, reqwest::Client::new(), move |s| { let _ = tx.send(s); }));
        let (got, _ws) = timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        let mut seen = vec![];
        while let Ok(Some(s)) = timeout(Duration::from_millis(300), rx.recv()).await {
            seen.push(s);
        }
        task.abort();
        assert_eq!(got, ["40", r#"42["list"]"#, r#"42["addclient","10.1.0.217"]"#]); // listened, sent nothing else
        // Each status as (stopped at line, progress, state), repeats dropped.
        let mut steps: Vec<_> = seen.iter().map(|s| (s.stalled.map(|a| a.line), s.progress, s.state.as_str())).collect();
        steps.dedup();
        let at = |w| steps.iter().position(|&s| s == w).unwrap_or_else(|| panic!("no {w:?} in {steps:?}"));
        let stalled = at((Some(40), Some(40.0), "printing"));
        let moving = at((None, Some(41.0), "printing"));
        let again = at((Some(41), Some(41.0), "printing"));
        let ended = at((None, Some(41.0), "cancelled"));
        assert!(stalled < moving && moving < again && again < ended, "{steps:?}");
    }

    /// gSender says "paused" before why: the pause reaches the UI (and the alert) with the reason and the line.
    #[tokio::test]
    async fn gsender_pause_carries_line_and_reason() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut ws = accept_async(s).await.unwrap();
            let mut got = vec![];
            ws.send(Message::text(r#"0{"sid":"s","pingInterval":25000,"pingTimeout":60000}"#)).await.unwrap();
            while let Some(Ok(Message::Text(m))) = ws.next().await {
                let m = m.to_string();
                got.push(m.clone());
                match parse(&m) {
                    Packet::Connect => ws.send(Message::text(r#"40{"sid":"x"}"#)).await.unwrap(),
                    Packet::Event(n, _) if n == "list" => ws.send(Message::text(r#"42["serialport:list",[],[],[]]"#)).await.unwrap(),
                    Packet::Event(n, _) if n == "addclient" => {
                        for e in [
                            r#"42["controller:state","Grbl",{"status":{"activeState":"Run"}}]"#,
                            r#"42["sender:status",{"name":"part.nc","total":100,"sent":80,"received":80}]"#,
                            r#"42["workflow:state","running"]"#,
                        ] {
                            ws.send(Message::text(e)).await.unwrap();
                        }
                        sleep(Duration::from_millis(200)).await;
                        ws.send(Message::text(r#"42["workflow:state","paused"]"#)).await.unwrap();
                        sleep(Duration::from_millis(300)).await; // the reason follows with the next status
                        ws.send(Message::text(r#"42["sender:status",{"name":"part.nc","total":100,"sent":81,"received":80,"hold":true,"holdReason":{"err":"error:2 (Bad number format)"}}]"#)).await.unwrap();
                        return (got, ws);
                    }
                    _ => {}
                }
            }
            panic!("client went away");
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let target = Target { app: App::Gsender, url: format!("http://127.0.0.1:{port}"), login: None, machine: Some("10.1.0.217".into()), stall: Arc::new(|| Duration::ZERO) };
        let task = tokio::spawn(watch("g".into(), "3030".into(), target, reqwest::Client::new(), move |s| { let _ = tx.send(s); }));
        let (got, _ws) = timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        let mut seen = vec![];
        while let Ok(Some(s)) = timeout(Duration::from_millis(300), rx.recv()).await {
            seen.push(s);
        }
        task.abort();
        assert_eq!(got, ["40", r#"42["list"]"#, r#"42["addclient","10.1.0.217"]"#]); // listened, sent nothing else
        let first = seen.iter().find(|s| s.state == "paused").expect("no pause");
        let want = Pause { at: Some(LineAt { line: 80, sent: 81, total: 100 }), reason: Some("error:2 (Bad number format)".into()) };
        assert_eq!(first.paused.as_ref(), Some(&want));
    }

    /// A fake CNCjs 1.14 (no `attach`): `open` goes out only for the port it reports open.
    #[tokio::test]
    async fn cncjs_falls_back_to_open_only_on_an_open_port() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            // POST /api/signin, then the socket.io 2 WebSocket.
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = tokio::io::AsyncReadExt::read(&mut s, &mut buf).await.unwrap();
            assert!(String::from_utf8_lossy(&buf[..n]).starts_with("POST /api/signin"));
            let body = r#"{"enabled":false,"token":"T","name":""}"#;
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await.unwrap();
            drop(s);
            let (s, _) = l.accept().await.unwrap();
            let mut ws = accept_async(s).await.unwrap();
            ws.send(Message::text(r#"0{"sid":"s","pingInterval":25000}"#)).await.unwrap();
            ws.send(Message::text("40")).await.unwrap(); // socket.io 2 joins the default namespace itself
            let mut got = vec![];
            while let Some(Ok(Message::Text(m))) = ws.next().await {
                let m = m.to_string();
                got.push(m.clone());
                match parse(&m) {
                    Packet::Event(n, _) if n == "list" => {
                        ws.send(Message::text(r#"42["serialport:list",[{"port":"/dev/ttyACM0","inuse":true}]]"#)).await.unwrap();
                    }
                    Packet::Event(n, _) if n == "attach" => {} // old CNCjs: no such handler, no ack
                    Packet::Event(n, a) if n == "open" => {
                        assert_eq!(a, vec![json!("/dev/ttyACM0"), json!({})]);
                        let id = m[2..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>();
                        ws.send(Message::text(format!("43{id}[null]"))).await.unwrap();
                        ws.send(Message::text(r#"42["workflow:state","idle"]"#)).await.unwrap();
                        return (got, ws);
                    }
                    _ => {}
                }
            }
            panic!("client went away");
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(watch("c".into(), "cnc".into(), Target { app: App::Cncjs, url: format!("http://127.0.0.1:{port}"), login: None, machine: None, stall: Arc::new(|| Duration::ZERO) }, reqwest::Client::new(), move |s| { let _ = tx.send(s); }));
        let (got, _ws) = timeout(Duration::from_secs(10), server).await.unwrap().unwrap();
        let mut last = None;
        while let Ok(Some(s)) = timeout(Duration::from_millis(300), rx.recv()).await {
            last = Some(s);
        }
        task.abort();
        let names: Vec<_> = got.iter().filter_map(|m| match parse(m) { Packet::Event(n, _) => Some(n), _ => None }).collect();
        assert_eq!(names, ["list", "attach", "list", "open"]);
        let s = last.unwrap();
        assert_eq!((s.online, s.error), (true, None));
    }

    #[tokio::test]
    async fn ugs_pendant_is_polled() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = tokio::io::AsyncReadExt::read(&mut s, &mut buf).await.unwrap();
                assert!(String::from_utf8_lossy(&buf[..n]).starts_with("GET /api/v1/status/getStatus"));
                let body = r#"{"state":"HOLD","rowCount":10,"completedRowCount":5,"fileName":"a.nc","sendDuration":1,"workCoord":{"x":0,"y":0,"z":0}}"#;
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await.unwrap();
            }
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(watch("u".into(), "cnc".into(), Target { app: App::Ugs, url: format!("http://127.0.0.1:{port}"), login: None, machine: None, stall: Arc::new(|| Duration::ZERO) }, reqwest::Client::new(), move |s| { let _ = tx.send(s); }));
        let s = timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        task.abort();
        assert_eq!((s.online, s.state.as_str(), s.progress, s.file.as_deref()), (true, "paused", Some(50.0), Some("a.nc")));
    }
}
