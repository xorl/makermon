mod cams;
mod codes;
mod discover;
mod notifiers;
mod printers;
mod senders;
mod projects;
mod shop;
mod tray;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use printers::Status;
use serde::{Deserialize, Serialize};
use tauri::{
    async_runtime::{spawn, JoinHandle},
    ipc::{Channel, Response},
    AppHandle, Emitter, Manager, State,
};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_notification::NotificationExt;

/// Saved to devices.json in the app config dir. Secrets (access codes, API keys) are NOT in here:
/// they live in the OS credential store (macOS Keychain / Windows Credential Manager).
#[derive(Serialize, Deserialize, Clone)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Device {
    Bambu {
        id: String,
        name: String,
        host: String,
        serial: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cam: Option<cams::Cam>,
    },
    Moonraker {
        id: String,
        name: String,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cam: Option<cams::Cam>,
    },
    Grbl {
        id: String,
        name: String,
        host: String,
        port: u16,
        #[serde(default)]
        udp: bool,
        camera_url: Option<String>,
        /// Added as FluidNC (labels it; the protocol is the same GRBL one).
        #[serde(default)]
        fluidnc: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cam: Option<cams::Cam>,
    },
    /// A CNC watched through the sender app that drives it (gSender, CNCjs, UGS…). GRBL controllers take one
    /// connection, so this is how to see a job without taking the machine from the sender. Watch only.
    Sender {
        id: String,
        name: String,
        app: senders::App,
        url: String,
        /// CNCjs sign-in name, when it has users set up. The password is in the credential store.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
        /// The machine's port as the sender names it (gSender: the controller's IP for Wi-Fi / Ethernet), for a
        /// machine the sender's port list doesn't show.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cam: Option<cams::Cam>,
    },
}
impl Device {
    fn id(&self) -> &str {
        match self {
            Self::Bambu { id, .. } | Self::Moonraker { id, .. } | Self::Grbl { id, .. } | Self::Sender { id, .. } => id,
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::Bambu { name, .. } | Self::Moonraker { name, .. } | Self::Grbl { name, .. } | Self::Sender { name, .. } => name,
        }
    }
    /// The extra (RTSP/ONVIF/HTTP) camera.
    fn cam(&self) -> Option<&cams::Cam> {
        match self {
            Self::Bambu { cam, .. } | Self::Moonraker { cam, .. } | Self::Grbl { cam, .. } | Self::Sender { cam, .. } => cam.as_ref(),
        }
    }
    fn cam_mut(&mut self) -> &mut Option<cams::Cam> {
        match self {
            Self::Bambu { cam, .. } | Self::Moonraker { cam, .. } | Self::Grbl { cam, .. } | Self::Sender { cam, .. } => cam,
        }
    }
    /// Has a camera of its own (printers do; a CNC only with a camera URL; a sender's machine only the extra one).
    fn builtin_cam(&self) -> bool {
        !matches!(self, Self::Grbl { camera_url: None, .. } | Self::Sender { .. })
    }
}

/// How to send commands to a running monitor. Moonraker needs none: it's plain HTTP.
enum Ctl {
    Bambu { client: rumqttc::AsyncClient, serial: String },
    Grbl(tokio::sync::mpsc::UnboundedSender<Vec<u8>>),
}

#[derive(Default)]
struct Mon {
    devices: Mutex<Vec<Device>>,
    statuses: Mutex<HashMap<String, Status>>,
    tasks: Mutex<HashMap<String, JoinHandle<()>>>,
    cams: Mutex<HashMap<String, JoinHandle<()>>>,
    /// When each device's live camera last gave up, so a manual retry can't hammer it.
    cam_failed: Mutex<HashMap<String, std::time::Instant>>,
    ctl: Mutex<HashMap<String, Ctl>>,
    settings: Mutex<Settings>,
    /// Last text shown in the tray menu, to skip rebuilding it when nothing visible changed.
    tray_key: Mutex<String>,
    shop: Mutex<HashMap<String, shop::Shop>>,
    /// When each device's last status arrived, to add up run hours.
    seen: Mutex<HashMap<String, std::time::Instant>>,
    /// Newer GitHub release found by the update check: (version tag, release page URL).
    update: Mutex<Option<(String, String)>>,
    watch: Mutex<HashMap<String, shop::Watch>>,
    /// Jobs in progress, mirrored to jobs.json so a power cut or restart doesn't lose them.
    jobs: Mutex<HashMap<String, shop::Open>>,
    /// Last mid-job save of jobs.json + shop.json.
    checkpoint: Mutex<Option<std::time::Instant>>,
    projects: Mutex<Vec<projects::Project>>,
    /// Rows waiting to go to Google Sheets, mirrored to sheet_outbox.json so they survive a restart.
    outbox: Mutex<Vec<projects::Outgoing>>,
    outbox_wake: tokio::sync::Notify,
    sheets: Mutex<HashMap<String, SheetState>>,
    /// Last send error per notification service (cleared when one gets through), shown on its panel.
    notify_errors: Mutex<HashMap<String, String>>,
    http: reqwest::Client,
}

/// settings.json in the app config dir.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Settings {
    /// Master switch for job alerts (desktop + notification services). The test button ignores it.
    notify: bool,
    /// Push-notification services (notifiers.rs), each with its own event switches. Secrets are in the
    /// credential store. Owned by the backend: set_settings keeps these.
    notifiers: Vec<notifiers::Notifier>,
    /// Before notification services there was one Discord webhook: read once to move it into `notifiers`, never written.
    #[serde(skip_serializing)]
    discord: Option<bool>,
    #[serde(skip_serializing)]
    discord_events: Option<notifiers::Events>,
    /// Menu-bar/tray icon.
    tray: bool,
    /// macOS: drop the Dock icon while the tray is on.
    hide_dock: bool,
    /// The close button hides the window to the tray instead of quitting (only while the tray is on).
    close_to_tray: bool,
    /// Launch at login (macOS login item / Windows Run key). The OS holds the real value; see get_settings.
    autostart: bool,
    /// Open hidden in the tray (or minimized when the tray is off) instead of showing the window.
    start_minimized: bool,
    /// Look for a newer GitHub release at launch and then once a day.
    check_updates: bool,
    /// Release tag already announced with a notification, so each release notifies once.
    notified_release: String,
    /// "Bed cooled, ready to remove the part" below this °C after a job that heated the bed. 0 = off.
    bed_cool: u8,
    /// Alert when a running job shows no progress for this many minutes. 0 = off.
    stall_min: u16,
    /// Alert when a job watched through gSender or CNCjs shows running but its sent/received line counts stand
    /// still this many seconds (the controller stopped answering). 0 = off, else 10-3600.
    sender_stall_s: u16,
    /// Progress % to notify at. 100 = the "finished" notice; failures/cancels/alarms always notify.
    milestones: Vec<u8>,
}
impl Default for Settings {
    fn default() -> Self {
        Self { notify: true, notifiers: vec![], discord: None, discord_events: None, tray: true, hide_dock: false, close_to_tray: true, autostart: false, start_minimized: false, check_updates: true, notified_release: String::new(), bed_cool: 35, stall_min: 30, sender_stall_s: 60, milestones: vec![100] }
    }
}

/// The kinds of alert, each switchable per notification service.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ev {
    Finished,
    Progress,
    Failed,
    Cancelled,
    Paused,
    Alarm,
    Stuck,
    BedCool,
    Maintenance,
    Plug,
}
impl Ev {
    /// The event behind a `printers::transition` verb.
    fn from_verb(verb: &str) -> Option<Ev> {
        Some(match verb {
            "finished" => Ev::Finished,
            "failed" => Ev::Failed,
            "was cancelled" => Ev::Cancelled,
            "paused" => Ev::Paused,
            "raised an alarm" => Ev::Alarm,
            _ => return None,
        })
    }
}

impl Ev {
    /// Sent as `event` by the webhook service.
    fn name(self) -> &'static str {
        match self {
            Ev::Finished => "finished",
            Ev::Progress => "progress",
            Ev::Failed => "failed",
            Ev::Cancelled => "cancelled",
            Ev::Paused => "paused",
            Ev::Alarm => "alarm",
            Ev::Stuck => "stuck",
            Ev::BedCool => "bed_cool",
            Ev::Maintenance => "maintenance",
            Ev::Plug => "plug",
        }
    }
    fn on(self, e: &notifiers::Events) -> bool {
        match self {
            Ev::Finished => e.finished,
            Ev::Progress => e.progress,
            Ev::Failed => e.failed,
            Ev::Cancelled => e.cancelled,
            Ev::Paused => e.paused,
            Ev::Alarm => e.alarm,
            Ev::Stuck => e.stuck,
            Ev::BedCool => e.bed_cool,
            Ev::Maintenance => e.maintenance,
            Ev::Plug => e.plug,
        }
    }
}

// ---------- secrets ----------

/// The single Discord webhook of older versions; moved into a notification service at launch.
const DISCORD: &str = "discord_webhook";
/// A notification service's secret fields, as a JSON map.
fn notify_key(id: &str) -> String {
    format!("notify:{id}")
}
fn device_key(id: &str) -> String {
    format!("device:{id}")
}
/// The extra camera's password.
fn cam_key(id: &str) -> String {
    format!("cam:{id}")
}
// All secrets live in ONE credential-store item ("makermon"/"secrets", a JSON map), read once at launch and
// cached: one macOS Keychain prompt per app build instead of one per secret per read.
// Windows caps one credential at 2560 bytes of UTF-16, so there the map is split over "secrets", "secrets.1", ….
// None = the store couldn't be read (e.g. access denied): writes are refused so a partial map never overwrites it.
static SECRETS: std::sync::LazyLock<Mutex<Option<HashMap<String, String>>>> = std::sync::LazyLock::new(|| Mutex::new(None));

/// UTF-16 units per credential item: under Windows' 1280, unlimited elsewhere (one item, one Keychain prompt).
const CHUNK: usize = if cfg!(windows) { 1200 } else { usize::MAX };

fn vault(part: usize) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new("makermon", &if part == 0 { "secrets".to_string() } else { format!("secrets.{part}") })
}

/// Splits on character boundaries into pieces of at most CHUNK UTF-16 units (at least one piece).
fn chunks(s: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut units = 0;
    for c in s.chars() {
        if units + c.len_utf16() > CHUNK {
            out.push(String::new());
            units = 0;
        }
        units += c.len_utf16();
        out.last_mut().unwrap().push(c);
    }
    out
}

/// The map's JSON, joined from its pieces. Falls back to the first piece alone when it parses by itself:
/// leftover pieces from a longer map whose clean-up was cut short.
fn read_vault() -> keyring::Result<String> {
    let first = vault(0)?.get_password()?;
    let mut all = first.clone();
    for i in 1.. {
        match vault(i).and_then(|e| e.get_password()) {
            Ok(p) => all += &p,
            Err(keyring::Error::NoEntry) => break,
            Err(e) => return Err(e),
        }
    }
    let parses = |j: &str| serde_json::from_str::<HashMap<String, String>>(j).is_ok();
    Ok(if !parses(&all) && parses(&first) { first } else { all })
}

/// `legacy`: keys stored one-item-each by older versions; moved into the single item on first launch.
fn load_secrets(legacy: &[String]) {
    let map = match read_vault() {
        Ok(json) => serde_json::from_str(&json).map_err(|e| eprintln!("credential store: unreadable secrets: {e}")).ok(),
        Err(keyring::Error::NoEntry) => {
            let old: HashMap<String, String> = legacy.iter()
                .filter_map(|k| Some((k.clone(), keyring::Entry::new("makermon", k).ok()?.get_password().ok()?)))
                .collect();
            if !old.is_empty() {
                match write_secrets(&old) {
                    Ok(()) => old.keys().for_each(|k| { let _ = keyring::Entry::new("makermon", k).and_then(|e| e.delete_credential()); }),
                    Err(e) => eprintln!("{e}"), // old items stay; migration retries next launch
                }
            }
            Some(old)
        }
        Err(e) => {
            eprintln!("credential store: {e}");
            None
        }
    };
    *SECRETS.lock().unwrap() = map;
}
fn write_secrets(map: &HashMap<String, String>) -> Result<(), String> {
    let parts = chunks(&serde_json::to_string(map).unwrap());
    let err = |e: keyring::Error| format!("credential store: {e}");
    // ponytail: the pieces aren't written atomically; a crash between two writes can leave a map that doesn't parse.
    for (i, p) in parts.iter().enumerate().skip(1) {
        vault(i).and_then(|e| e.set_password(p)).map_err(err)?;
    }
    vault(0).and_then(|e| e.set_password(&parts[0])).map_err(err)?;
    for i in parts.len().. {
        if vault(i).and_then(|e| e.delete_credential()).is_err() {
            break; // no more old pieces
        }
    }
    Ok(())
}
fn get_secret(key: &str) -> Option<String> {
    SECRETS.lock().unwrap().as_ref()?.get(key).cloned()
}
fn set_secret(key: &str, val: Option<&str>) -> Result<(), String> {
    let mut guard = SECRETS.lock().unwrap();
    let map = guard.as_mut().ok_or("credential store couldn't be read at launch (access denied?): restart MakerMon and allow access")?;
    let mut next = map.clone();
    match val.filter(|v| !v.is_empty()) {
        Some(v) => next.insert(key.to_string(), v.to_string()),
        None => next.remove(key),
    };
    if next != *map {
        write_secrets(&next)?;
        *map = next;
    }
    Ok(())
}

// ---------- persistence ----------

fn devices_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_config_dir().map_err(|e| e.to_string())?.join("devices.json"))
}
fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_config_dir().map_err(|e| e.to_string())?.join("settings.json"))
}
fn shop_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_config_dir().map_err(|e| e.to_string())?.join("shop.json"))
}
fn save_shop(app: &AppHandle) -> Result<(), String> {
    let json = serde_json::to_string_pretty(&*app.state::<Mon>().shop.lock().unwrap()).unwrap();
    write_atomic(&shop_path(app)?, json.as_bytes())
}
/// Write to a temp file, flush it to disk, then rename over the old one, so a power cut mid-save leaves
/// either the old file or the new one, never half of each (a corrupt devices.json or shop.json would stop
/// the app starting). Every JSON file the app keeps is saved this way.
fn write_atomic(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    f.write_all(data).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}
fn jobs_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_config_dir().map_err(|e| e.to_string())?.join("jobs.json"))
}
fn save_jobs(app: &AppHandle) {
    let json = serde_json::to_string_pretty(&*app.state::<Mon>().jobs.lock().unwrap()).unwrap();
    if let Err(e) = jobs_path(app).and_then(|p| write_atomic(&p, json.as_bytes())) {
        eprintln!("jobs.json: {e}");
    }
}
fn write_settings(app: &AppHandle, s: &Settings) -> Result<(), String> {
    write_atomic(&settings_path(app)?, serde_json::to_string_pretty(s).unwrap().as_bytes())
}
fn projects_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_config_dir().map_err(|e| e.to_string())?.join("projects.json"))
}
fn outbox_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_config_dir().map_err(|e| e.to_string())?.join("sheet_outbox.json"))
}
fn save_projects(app: &AppHandle) -> Result<(), String> {
    let json = serde_json::to_string_pretty(&*app.state::<Mon>().projects.lock().unwrap()).unwrap();
    write_atomic(&projects_path(app)?, json.as_bytes())
}
fn save_outbox(app: &AppHandle) {
    let json = serde_json::to_string(&*app.state::<Mon>().outbox.lock().unwrap()).unwrap();
    if let Err(e) = outbox_path(app).and_then(|p| write_atomic(&p, json.as_bytes())) {
        eprintln!("sheet_outbox.json: {e}");
    }
}
fn history_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_config_dir().map_err(|e| e.to_string())?.join("history.jsonl"))
}
fn save(app: &AppHandle) -> Result<(), String> {
    let json = serde_json::to_string_pretty(&*app.state::<Mon>().devices.lock().unwrap()).unwrap();
    write_atomic(&devices_path(app)?, json.as_bytes())
}

// ---------- monitoring + notifications ----------

fn start(app: &AppHandle, d: Device) {
    let id = d.id().to_string();
    let a = app.clone();
    let on = move |s: Status| on_status(&a, s);
    let task = match d {
        Device::Bambu { id, name, host, serial, .. } => {
            let (client, el) = printers::bambu_client(&id, &host, get_secret(&device_key(&id)).unwrap_or_default());
            let ctl = Ctl::Bambu { client: client.clone(), serial: serial.clone() };
            app.state::<Mon>().ctl.lock().unwrap().insert(id.clone(), ctl);
            spawn(printers::bambu(id, name, serial, client, el, on))
        }
        Device::Moonraker { id, name, url, .. } => {
            let key = get_secret(&device_key(&id));
            spawn(printers::moonraker(id, name, url, key, app.state::<Mon>().http.clone(), on))
        }
        Device::Grbl { id, name, host, port, udp, .. } => {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            app.state::<Mon>().ctl.lock().unwrap().insert(id.clone(), Ctl::Grbl(tx));
            spawn(printers::grbl(id, name, host, port, udp, rx, on))
        }
        Device::Sender { id, name, app: kind, url, user, machine, .. } => {
            let login = user.map(|u| (u, get_secret(&device_key(&id)).unwrap_or_default()));
            let a = app.clone();
            let stall = std::sync::Arc::new(move || std::time::Duration::from_secs(a.state::<Mon>().settings.lock().unwrap().sender_stall_s.into()));
            let target = senders::Target { app: kind, url, login, machine, stall };
            spawn(senders::watch(id, name, target, app.state::<Mon>().http.clone(), on))
        }
    };
    app.state::<Mon>().tasks.lock().unwrap().insert(id, task);
}

fn on_status(app: &AppHandle, new: Status) {
    let prev = app.state::<Mon>().statuses.lock().unwrap().insert(new.id.clone(), new.clone());
    let _ = app.emit("status", &new);
    tray::refresh(app);
    let prev = prev.unwrap_or_default();
    workshop(app, &prev, &new);
    let Settings { notify: on, milestones: marks, bed_cool, stall_min, .. } = app.state::<Mon>().settings.lock().unwrap().clone();
    let walk = {
        let mon = app.state::<Mon>();
        let mut w = mon.watch.lock().unwrap();
        shop::watch(w.entry(new.id.clone()).or_default(), &prev, &new, std::time::Instant::now(), bed_cool, stall_min)
    };
    if !on {
        return;
    }
    match walk {
        Some(shop::Alert::BedCool(t)) => notify(app, Ev::BedCool, format!("{}: bed cooled to {t:.0}°", new.name), "Ready to remove the part".into()),
        // Already alerted below, and sooner, for a sender whose line counts stopped.
        Some(shop::Alert::Stalled(m)) if new.stalled.is_none() => {
            let what = new.file.clone().unwrap_or_default();
            alert(app, Ev::Stuck, format!("{} may be stuck", new.name), format!("No progress for {m} min · {what}"), Some(new.id.clone()));
        }
        _ => {}
    }
    if let Some(at) = new.stalled.filter(|_| prev.stalled.is_none()) {
        alert(app, Ev::Stuck, format!("{} may be stuck", new.name), stall_text(&at, new.file.as_deref()), Some(new.id.clone()));
    }
    if let Some(m) = printers::milestone(&prev, &new, &marks) {
        let eta = new.remaining_min.map(|r| format!(" · {}h{:02}m left", r as u64 / 60, r as u64 % 60)).unwrap_or_default();
        notify(app, Ev::Progress, format!("{} at {m}%", new.name), format!("{}{eta}", new.file.unwrap_or_default()));
    } else if let Some(verb) = printers::transition(&prev.state, &new.state) {
        if let Some(ev) = Ev::from_verb(verb).filter(|&e| e != Ev::Finished || marks.contains(&100)) {
            let body = match (&new.paused, ev) {
                (Some(p), Ev::Paused) => pause_text(p, new.file.as_deref()),
                _ => new.file.unwrap_or_default(),
            };
            alert(app, ev, format!("{} {verb}", new.name), body, Some(new.id.clone())); // with a camera photo on Discord
        }
    }
}

/// Run hours + maintenance reminders, and smart-plug rules. Independent of the notification switch.
fn workshop(app: &AppHandle, prev: &Status, new: &Status) {
    let mon = app.state::<Mon>();
    let now = std::time::Instant::now();
    let gap = mon.seen.lock().unwrap().insert(new.id.clone(), now).map(|t| now - t);
    let running = new.online && prev.state == "printing" && new.state == "printing";
    let ran = gap.filter(|g| running && g.as_secs() < 120).map_or(0.0, |g| g.as_secs_f64());
    let (due, plugs) = {
        let mut shops = mon.shop.lock().unwrap();
        let shop = shops.entry(new.id.clone()).or_default();
        let due = if ran > 0.0 { shop::tick(shop, ran / 3600.0) } else { vec![] };
        let events = if new.online { shop::events(&prev.state, &new.state) } else { vec![] };
        (due, shop.plugs.iter().filter(|p| events.contains(&p.event)).cloned().collect::<Vec<_>>())
    };
    record_job(app, prev, new, ran);
    // Mid-job checkpoint once a minute, so a power cut loses at most a minute of run time and job history.
    let checkpoint = running && {
        let mut last = mon.checkpoint.lock().unwrap();
        let due = last.is_none_or(|t| t.elapsed().as_secs() >= 60);
        if due {
            *last = Some(now);
        }
        due
    };
    if checkpoint {
        save_jobs(app);
    }
    if prev.state == "printing" && new.state != "printing" || !due.is_empty() || checkpoint {
        if let Err(e) = save_shop(app) {
            eprintln!("shop.json: {e}");
        }
    }
    for task in due {
        notify(app, Ev::Maintenance, format!("{}: maintenance due", new.name), task);
    }
    for p in plugs {
        let (a, id, name) = (app.clone(), new.id.clone(), new.name.clone());
        spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(p.delay.into())).await;
            let state = a.state::<Mon>().statuses.lock().unwrap().get(&id).map(|s| s.state.clone()).unwrap_or_default();
            if p.delay > 0 && !shop::still(p.event, &state) {
                return; // e.g. the next job started during the dust collector's run-on
            }
            if let Err(e) = fire(&a.state::<Mon>().http, &p).await {
                notify(&a, Ev::Plug, format!("{name}: smart plug failed"), e); // an interlock that didn't switch must be loud
            }
        });
    }
}

/// Job history: track the job in progress (jobs.json) and append it to history.jsonl when it ends or is lost.
fn record_job(app: &AppHandle, prev: &Status, new: &Status, ran: f64) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let (done, started) = {
        let mon = app.state::<Mon>();
        let mut jobs = mon.jobs.lock().unwrap();
        let mut open = jobs.remove(&new.id);
        let r = shop::track(&mut open, prev, new, ran, now);
        if let Some(o) = open {
            jobs.insert(new.id.clone(), o);
        }
        r
    };
    if started || done.is_some() {
        save_jobs(app);
    }
    if let Some(job) = done {
        append_history(app, job);
    }
}

fn append_history(app: &AppHandle, mut job: shop::Job) {
    use std::io::{Read, Seek, SeekFrom, Write};
    count_job(app, &mut job);
    // ponytail: append-only file read whole by the History tab; fine for years of jobs, rotate if it ever gets slow.
    let res = history_path(app).and_then(|p| {
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        let mut f = std::fs::OpenOptions::new().create(true).read(true).append(true).open(p).map_err(|e| e.to_string())?;
        // A power cut can leave a torn last line; start on a fresh one so this record isn't glued to it.
        let mut last = [b'\n'];
        if f.metadata().map_err(|e| e.to_string())?.len() > 0 {
            f.seek(SeekFrom::End(-1)).and_then(|_| f.read_exact(&mut last)).map_err(|e| e.to_string())?;
        }
        let lead = if last[0] == b'\n' { "" } else { "\n" };
        let line = format!("{lead}{}\n", serde_json::to_string(&job).unwrap());
        f.write_all(line.as_bytes()).and_then(|_| f.sync_data()).map_err(|e| e.to_string())
    });
    if let Err(e) = res {
        eprintln!("history.jsonl: {e}");
    }
    let _ = app.emit("job", &job);
}

// ---------- projects + Google Sheets ----------

/// The secret the project's Apps Script checks.
fn sheet_key(id: &str) -> String {
    format!("sheet:{id}")
}

/// How a project's sheet link is doing, shown on the project (never as a pop-up).
#[derive(Serialize, Clone, Default)]
struct SheetState {
    /// Spreadsheet name, from the script's last reply.
    name: Option<String>,
    /// Last send failed with this; the rows wait and are retried every minute.
    error: Option<String>,
    /// Unix seconds of the last successful send.
    sent: Option<u64>,
}

#[derive(Serialize, Clone)]
struct ProjectsView {
    projects: Vec<projects::Project>,
    sheets: HashMap<String, SheetState>,
    /// Rows still waiting per project.
    pending: HashMap<String, usize>,
}

fn projects_view(app: &AppHandle) -> ProjectsView {
    let mon = app.state::<Mon>();
    let mut pending = HashMap::new();
    for o in mon.outbox.lock().unwrap().iter().filter(|o| o.job.is_some()) {
        *pending.entry(o.project.clone()).or_insert(0) += 1;
    }
    let projects = mon.projects.lock().unwrap().clone();
    let sheets = mon.sheets.lock().unwrap().clone();
    ProjectsView { projects, sheets, pending }
}
fn projects_changed(app: &AppHandle) {
    let _ = app.emit("projects", projects_view(app));
}

/// `job: None` = only refresh the sheet's progress tab (one such request per project is enough).
fn queue_sheet(app: &AppHandle, project: &str, job: Option<shop::Job>) {
    let mon = app.state::<Mon>();
    {
        let mut out = mon.outbox.lock().unwrap();
        if job.is_some() || !out.iter().any(|o| o.project == project && o.job.is_none()) {
            out.push(projects::Outgoing { project: project.to_string(), job });
        }
    }
    save_outbox(app);
    mon.outbox_wake.notify_one();
}

/// Counts a finished job for the project its file is listed in (if any), before it goes to history.
fn count_job(app: &AppHandle, job: &mut shop::Job) {
    let mon = app.state::<Mon>();
    let hit = {
        let mut ps = mon.projects.lock().unwrap();
        projects::record(&mut ps, job).map(|(i, complete)| (ps[i].id.clone(), ps[i].name.clone(), ps[i].sheet.is_some(), complete, ps[i].parts.len()))
    };
    let Some((id, name, sheet, complete, files)) = hit else { return };
    if let Err(e) = save_projects(app) {
        eprintln!("projects.json: {e}");
    }
    if sheet {
        queue_sheet(app, &id, Some(job.clone()));
    }
    if complete && mon.settings.lock().unwrap().notify {
        notify(app, Ev::Finished, format!("Project {name} complete"), format!("all {files} file{} printed", if files == 1 { "" } else { "s" }));
    }
    projects_changed(app);
}

/// Posts to the project's Apps Script; returns the spreadsheet's name.
async fn post_sheet(http: &reqwest::Client, p: &projects::Project, job: Option<&shop::Job>) -> Result<String, String> {
    let url = p.sheet.as_deref().ok_or("no sheet linked")?;
    let secret = get_secret(&sheet_key(&p.id)).ok_or("the sheet's secret is missing: copy the setup script again and redeploy it")?;
    let body = projects::payload(&secret, Some(p), job).to_string();
    // Google answers with a redirect to the script's output; reqwest follows it as a GET, which is what it expects.
    let r = http.post(url).header("content-type", "text/plain;charset=utf-8").body(body).timeout(std::time::Duration::from_secs(45)).send().await
        .map_err(|e| format!("couldn't reach Google: {e}"))?;
    let status = r.status();
    let text = r.text().await.map_err(|e| format!("couldn't reach Google: {e}"))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| match status.as_u16() {
        404 => "Google doesn't know this web app URL: copy it again from Deploy → Manage deployments".to_string(),
        _ => "Google didn't run the script: in Deploy → Manage deployments, set Who has access to Anyone (Execute as: Me)".to_string(),
    })?;
    if v["ok"] == true {
        Ok(v["sheet"].as_str().unwrap_or("your sheet").to_string())
    } else {
        Err(v["error"].as_str().unwrap_or("the script refused the request").to_string())
    }
}

/// Sends waiting rows in order. A project whose sheet fails keeps its rows (in order) for the next round.
async fn send_outbox(app: &AppHandle) {
    let mon = app.state::<Mon>().inner();
    let queue = mon.outbox.lock().unwrap().clone();
    if queue.is_empty() {
        return;
    }
    let mut failed = std::collections::HashSet::new();
    for o in queue {
        if failed.contains(&o.project) {
            continue;
        }
        let p = mon.projects.lock().unwrap().iter().find(|p| p.id == o.project).cloned();
        let res = match &p {
            Some(p) if p.sheet.is_some() => post_sheet(&mon.http, p, o.job.as_ref()).await.map(Some),
            _ => Ok(None), // project removed or unlinked since: drop the row
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        {
            let mut sheets = mon.sheets.lock().unwrap();
            let st = sheets.entry(o.project.clone()).or_default();
            match res {
                Ok(name) => {
                    if name.is_some() {
                        (st.name, st.error, st.sent) = (name, None, Some(now));
                    }
                    let same = |x: &projects::Outgoing| x.project == o.project && x.job.as_ref().map(|j| (&j.device, j.start)) == o.job.as_ref().map(|j| (&j.device, j.start));
                    let mut out = mon.outbox.lock().unwrap();
                    if let Some(i) = out.iter().position(same) {
                        out.remove(i);
                    }
                }
                Err(e) => {
                    st.error = Some(e);
                    failed.insert(o.project.clone());
                }
            }
        }
        save_outbox(app);
    }
    projects_changed(app);
}

async fn sheet_loop(app: AppHandle) {
    let mon = app.state::<Mon>().inner();
    loop {
        send_outbox(&app).await;
        let waiting = !mon.outbox.lock().unwrap().is_empty();
        let wait = std::time::Duration::from_secs(if waiting { 60 } else { 3600 });
        tokio::select! {
            _ = mon.outbox_wake.notified() => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

/// Switches a plug. Ok: what the plug answered.
async fn fire(http: &reqwest::Client, p: &shop::Plug) -> Result<String, String> {
    let local = match p.kind {
        shop::PlugKind::Kasa => Some(tokio::time::timeout(std::time::Duration::from_secs(5), kasa(p)).await),
        shop::PlugKind::Wiz => Some(tokio::time::timeout(std::time::Duration::from_secs(5), wiz(p)).await),
        _ => None,
    };
    if let Some(answer) = local {
        return answer.unwrap_or_else(|_| Err("no answer within 5 s".into())).map_err(|e| format!("{}: {e}", p.host.trim()));
    }
    let url = shop::url(p)?;
    let r = http.get(&url).timeout(std::time::Duration::from_secs(5)).send().await.map_err(|e| format!("{}: {e}", p.host))?;
    let status = r.status();
    let answer = shop::http_answer(&status.to_string(), &r.text().await.unwrap_or_default());
    if status.is_success() { Ok(answer) } else { Err(format!("{}: {answer}", p.host)) }
}

/// One Kasa request over TCP; the reply comes back framed the same way, with a 4-byte length first.
async fn kasa(p: &shop::Plug) -> Result<String, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(shop::kasa_addr(p)?).await.map_err(|e| e.to_string())?;
    s.write_all(&shop::kasa_request(p.on)).await.map_err(|e| e.to_string())?;
    let len = s.read_u32().await.map_err(|e| e.to_string())? as usize;
    if len > 64 * 1024 {
        return Err("not a Kasa plug (unexpected answer)".into());
    }
    let mut reply = vec![0; len];
    s.read_exact(&mut reply).await.map_err(|e| e.to_string())?;
    shop::kasa_reply(&reply)
}

/// One WiZ request over UDP. A datagram can get lost, so it's resent every second until the plug answers
/// (setting the same state twice is harmless); the caller's 5 s timeout ends it.
async fn wiz(p: &shop::Plug) -> Result<String, String> {
    let s = tokio::net::UdpSocket::bind("0.0.0.0:0").await.map_err(|e| e.to_string())?;
    s.connect(shop::wiz_addr(p)?).await.map_err(|e| e.to_string())?;
    let req = shop::wiz_request(p.on);
    let mut buf = [0u8; 2048];
    loop {
        s.send(req.as_bytes()).await.map_err(|e| e.to_string())?;
        if let Ok(got) = tokio::time::timeout(std::time::Duration::from_secs(1), s.recv(&mut buf)).await {
            let n = got.map_err(|e| e.to_string())?;
            return shop::wiz_reply(&buf[..n]);
        }
    }
}

/// "line X of Y", plus lines that went out without an answer: where to restart a sender's job from.
fn line_text(at: &printers::LineAt) -> String {
    match at.sent.saturating_sub(at.line) {
        0 => format!("line {} of {}", at.line, at.total),
        n => format!("line {} of {} ({n} more sent, never acknowledged)", at.line, at.total),
    }
}

/// The stall alert's text: where the job stopped, so it can be restarted from that line.
fn stall_text(at: &printers::LineAt, file: Option<&str>) -> String {
    let file = file.map(|f| format!(" · {f}")).unwrap_or_default();
    format!("Stopped at {}, though still shown as running. Check the controller's connection.{file}", line_text(at))
}

/// A sender's pause: where, and why it says it paused ("error:2 (Bad number format)", "M6 tool change").
fn pause_text(p: &printers::Pause, file: Option<&str>) -> String {
    let at = p.at.as_ref().map(|a| format!("Paused at {}", line_text(a))).unwrap_or_else(|| "Paused".into());
    let why = p.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default();
    let file = file.map(|f| format!(" · {f}")).unwrap_or_default();
    format!("{at}{why}{file}")
}

fn notify(app: &AppHandle, ev: Ev, title: String, body: String) {
    alert(app, ev, title, body, None);
}

/// Desktop notification, plus every enabled notification service that has `ev` ticked. `photo`: device whose
/// camera frame goes with services that can carry one.
fn alert(app: &AppHandle, ev: Ev, title: String, body: String, photo: Option<String>) {
    if let Err(e) = app.notification().builder().title(&title).body(&body).show() {
        eprintln!("notification: {e}");
    }
    let targets: Vec<notifiers::Notifier> = {
        let mon = app.state::<Mon>();
        let s = mon.settings.lock().unwrap();
        s.notifiers.iter().filter(|n| n.enabled && ev.on(&n.events)).cloned().collect()
    };
    if targets.is_empty() {
        return;
    }
    let a = app.clone();
    spawn(async move {
        // One camera grab for all of them. No camera, or busy (the P1S allows one viewer): text alone.
        let wants = targets.iter().any(|n| notifiers::kind(&n.kind).is_some_and(|k| k.photo));
        let jpg = match photo.filter(|_| wants) {
            Some(id) => grab(&a, &id).await.ok(),
            None => None,
        };
        let jpg = std::sync::Arc::new(jpg);
        for n in targets {
            let (a, jpg, title, body) = (a.clone(), jpg.clone(), title.clone(), body.clone());
            spawn(async move {
                let _ = deliver(&a, &n, &title, &body, ev.name(), jpg.as_deref()).await;
            });
        }
    });
}

/// Sends through one service and records how it went for its panel.
async fn deliver(app: &AppHandle, n: &notifiers::Notifier, title: &str, body: &str, event: &str, jpg: Option<&[u8]>) -> Result<(), String> {
    let secrets: HashMap<String, String> = get_secret(&notify_key(&n.id)).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
    let photo = jpg.filter(|_| notifiers::kind(&n.kind).is_some_and(|k| k.photo));
    let http = app.state::<Mon>().http.clone();
    let res = notifiers::send(&http, n, &secrets, &notifiers::Msg { title, body, event, photo }).await;
    {
        let mon = app.state::<Mon>();
        let mut errs = mon.notify_errors.lock().unwrap();
        match &res {
            Ok(()) => errs.remove(&n.id),
            Err(e) => {
                eprintln!("{e}");
                errs.insert(n.id.clone(), e.clone())
            }
        };
        let _ = app.emit("notify_errors", &*errs);
    }
    res
}

/// Moves the single Discord webhook of older versions into a notification service, with its switches.
fn migrate_discord(app: &AppHandle) {
    let mon = app.state::<Mon>();
    let mut s = mon.settings.lock().unwrap();
    let (on, events) = (s.discord.take(), s.discord_events.take());
    let Some(hook) = get_secret(DISCORD) else { return };
    let id = format!("{:x}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    let secret = serde_json::json!({ "webhook_url": hook }).to_string();
    if let Err(e) = set_secret(&notify_key(&id), Some(&secret)) {
        return eprintln!("moving the Discord webhook: {e}");
    }
    let n = notifiers::Notifier { id, kind: "discord".into(), name: "Discord".into(), enabled: on.unwrap_or(true), events: events.unwrap_or_default(), config: HashMap::new() };
    s.notifiers.push(n);
    match write_settings(app, &s) {
        Ok(()) => drop(set_secret(DISCORD, None)),
        Err(e) => eprintln!("moving the Discord webhook: {e}"),
    }
}

// ---------- release check ----------

const REPO: &str = "xorl/makermon";
const UPDATE_EVERY: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// "v0.2.0" vs "0.1.9" → true. Numeric major.minor.patch; anything after '-' is ignored.
fn newer(tag: &str, current: &str) -> bool {
    let v = |s: &str| s.trim_start_matches('v').split(['.', '-']).take(3).map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    v(tag) > v(current)
}

/// Once shortly after launch, then once a day (of awake time). Only reads GitHub's public "latest release":
/// drafts and pre-releases are skipped, and nothing about the user is sent besides the app version in the User-Agent.
async fn update_loop(app: AppHandle) {
    tokio::time::sleep(std::time::Duration::from_secs(30)).await; // let the monitors connect first
    loop {
        if app.state::<Mon>().settings.lock().unwrap().check_updates {
            if let Err(e) = check_update(&app).await {
                eprintln!("update check: {e}"); // offline, rate-limited or private repo: try again tomorrow
            }
        }
        tokio::time::sleep(UPDATE_EVERY).await;
    }
}

async fn check_update(app: &AppHandle) -> Result<(), String> {
    let current = app.package_info().version.to_string();
    let mon = app.state::<Mon>();
    let r = mon.http.get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("User-Agent", format!("MakerMon/{current}"))
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(15))
        .send().await.map_err(|e| format!("couldn't reach GitHub: {e}"))?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("no published release found (the repo is private, or nothing has been published yet)".into());
    }
    let r: serde_json::Value = r.error_for_status().map_err(|e| format!("GitHub: {e}"))?
        .json().await.map_err(|e| e.to_string())?;
    let (Some(tag), Some(url)) = (r["tag_name"].as_str(), r["html_url"].as_str()) else { return Err("unexpected reply".into()) };
    if !newer(tag, &current) || !url.starts_with(&format!("https://github.com/{REPO}/releases/")) {
        return Ok(());
    }
    *mon.update.lock().unwrap() = Some((tag.into(), url.into()));
    tray::refresh(app); // the menu item becomes "Download MakerMon vX"
    let _ = app.emit("update", serde_json::json!({ "version": tag, "current": current }));
    let mut s = mon.settings.lock().unwrap().clone();
    if s.notified_release != tag {
        let _ = app.notification().builder().title(format!("MakerMon {tag} is available")).body(format!("You have {current}. Open MakerMon to download it.")).show();
        s.notified_release = tag.into();
        *mon.settings.lock().unwrap() = s.clone();
        write_settings(app, &s)?;
    }
    Ok(())
}

/// The "check now" button: Some(tag) when a newer release exists.
/// Tray menu "Check for Updates…": the window may be hidden, so the answer comes as a notification.
fn check_from_tray(app: &AppHandle) {
    let app = app.clone();
    spawn(async move {
        let body = match check_update(&app).await {
            Ok(()) => match app.state::<Mon>().update.lock().unwrap().clone() {
                Some((tag, _)) => format!("{tag} is available: choose Download in the menu."),
                None => format!("You're on the latest version ({}).", app.package_info().version),
            },
            Err(e) => e,
        };
        let _ = app.notification().builder().title("MakerMon updates").body(body).show();
    });
}

#[tauri::command]
async fn check_now(app: AppHandle) -> Result<Option<String>, String> {
    check_update(&app).await?;
    Ok(app.state::<Mon>().update.lock().unwrap().clone().map(|u| u.0))
}

#[tauri::command]
fn update_info(app: AppHandle) -> Option<serde_json::Value> {
    let (tag, _) = app.state::<Mon>().update.lock().unwrap().clone()?;
    Some(serde_json::json!({ "version": tag, "current": app.package_info().version.to_string() }))
}

/// Opens the release page found by the check (never a URL from the UI) in the default browser.
#[tauri::command]
fn open_release(app: AppHandle) -> Result<(), String> {
    let (_, url) = app.state::<Mon>().update.lock().unwrap().clone().ok_or("no update found")?;
    #[cfg(target_os = "macos")]
    let cmd = std::process::Command::new("open").arg(&url).spawn();
    #[cfg(windows)]
    let cmd = std::process::Command::new("explorer").arg(&url).spawn();
    #[cfg(not(any(target_os = "macos", windows)))]
    let cmd = std::process::Command::new("xdg-open").arg(&url).spawn();
    cmd.map(drop).map_err(|e| e.to_string())
}

// ---------- commands ----------

#[tauri::command]
fn list_devices(mon: State<Mon>) -> Vec<Device> {
    mon.devices.lock().unwrap().clone()
}

#[tauri::command]
fn statuses(mon: State<Mon>) -> Vec<Status> {
    mon.statuses.lock().unwrap().values().cloned().collect()
}

/// Checks and tidies a machine's connection fields before it is added or changed.
/// `has_secret`: a Bambu access code was given now or is already stored.
fn check_device(device: &mut Device, has_secret: bool) -> Result<(), String> {
    match device {
        Device::Bambu { host, serial, .. } => {
            (*host, *serial) = (host.trim().to_string(), serial.trim().to_string());
            if host.is_empty() || serial.is_empty() || !has_secret {
                return Err("Bambu printers need an IP, serial number and LAN access code".into());
            }
        }
        Device::Moonraker { url, .. } => {
            *url = url.trim().to_string();
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err("URL must start with http:// (e.g. http://192.168.1.60:7125)".into());
            }
        }
        Device::Grbl { host, port, camera_url, .. } => {
            *host = host.trim().to_string();
            if host.is_empty() || *port == 0 {
                return Err("GRBL / FluidNC machines need a host and port (telnet is usually 23)".into());
            }
            *camera_url = camera_url.take().map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
            if let Some(u) = camera_url {
                reqwest::Url::parse(u).map_err(|_| "Camera URL must be a full http:// snapshot URL")?;
            }
        }
        Device::Sender { app, url, user, machine, .. } => {
            *url = url.trim().trim_end_matches('/').to_string();
            if !url.starts_with("http://") || reqwest::Url::parse(url).map_or(true, |u| u.host_str().is_none()) {
                return Err(format!("{} needs its address, e.g. http://192.168.1.20:8000", app.label()));
            }
            *user = user.take().map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
            *machine = machine.take().map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        }
    }
    if let Some(c) = device.cam() {
        cams::validate(c)?;
    }
    Ok(())
}

#[tauri::command]
fn add_device(app: AppHandle, mut device: Device, secret: Option<String>) -> Result<Device, String> {
    let secret = secret.filter(|s| !s.is_empty());
    check_device(&mut device, secret.is_some())?;
    let new_id = format!("{:x}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    match &mut device {
        Device::Bambu { id, .. } | Device::Moonraker { id, .. } | Device::Grbl { id, .. } | Device::Sender { id, .. } => *id = new_id.clone(),
    }
    set_secret(&device_key(&new_id), secret.as_deref())?;
    app.state::<Mon>().devices.lock().unwrap().push(device.clone());
    save(&app)?;
    start(&app, device.clone());
    tray::refresh(&app);
    Ok(device)
}

/// Change a machine's name and connection (host, port, URL…) in place. It keeps its id, so its job history,
/// run hours, maintenance, macros, plugs and extra camera stay with it. `secret`: empty or None keeps the stored one.
#[tauri::command]
fn update_device(app: AppHandle, mut device: Device, secret: Option<String>) -> Result<Device, String> {
    let secret = secret.filter(|s| !s.is_empty());
    let id = device.id().to_string();
    let mon = app.state::<Mon>();
    let old = mon.devices.lock().unwrap().iter().find(|d| d.id() == id).cloned().ok_or("unknown device")?;
    if std::mem::discriminant(&old) != std::mem::discriminant(&device) {
        return Err("A machine's type can't be changed: remove it and add it again".into());
    }
    *device.cam_mut() = old.cam().cloned(); // the extra camera is edited on the machine's page
    check_device(&mut device, secret.is_some() || get_secret(&device_key(&id)).is_some())?;
    // Stop the old connection (and a camera feed that used the old address) before the new one starts.
    for map in [&mon.tasks, &mon.cams] {
        if let Some(t) = map.lock().unwrap().remove(&id) {
            t.abort();
        }
    }
    mon.cam_failed.lock().unwrap().remove(&id);
    mon.ctl.lock().unwrap().remove(&id);
    if let Some(s) = &secret {
        set_secret(&device_key(&id), Some(s))?;
    }
    if let Some(d) = mon.devices.lock().unwrap().iter_mut().find(|d| d.id() == id) {
        *d = device.clone();
    }
    save(&app)?;
    start(&app, device.clone());
    tray::refresh(&app);
    Ok(device)
}

/// Reconnect now instead of waiting for the next retry (the error's [ retry ] button). Only the status
/// connection restarts; a camera feed carries on.
#[tauri::command]
fn retry_device(app: AppHandle, id: String) -> Result<(), String> {
    let mon = app.state::<Mon>();
    let dev = mon.devices.lock().unwrap().iter().find(|d| d.id() == id).cloned().ok_or("unknown device")?;
    if let Some(t) = mon.tasks.lock().unwrap().remove(&id) {
        t.abort();
    }
    mon.ctl.lock().unwrap().remove(&id);
    start(&app, dev);
    Ok(())
}

#[tauri::command]
fn remove_device(app: AppHandle, id: String) -> Result<(), String> {
    let mon = app.state::<Mon>();
    for map in [&mon.tasks, &mon.cams] {
        if let Some(t) = map.lock().unwrap().remove(&id) {
            t.abort();
        }
    }
    if let Some(t) = mon.cams.lock().unwrap().remove(&format!("{id}#2")) {
        t.abort();
    }
    set_secret(&cam_key(&id), None)?;
    mon.statuses.lock().unwrap().remove(&id);
    mon.ctl.lock().unwrap().remove(&id);
    let open = mon.jobs.lock().unwrap().remove(&id);
    if let Some(o) = open {
        let mut job = o.job;
        (job.end, job.run_s, job.result) = (o.seen.max(job.start), o.run as u64, "interrupted".into());
        save_jobs(&app);
        append_history(&app, job);
    }
    mon.devices.lock().unwrap().retain(|d| d.id() != id);
    save(&app)?;
    if mon.shop.lock().unwrap().remove(&id).is_some() {
        save_shop(&app)?;
    }
    tray::refresh(&app);
    set_secret(&device_key(&id), None)
}

#[tauri::command]
async fn discover(app: AppHandle) -> Result<Vec<discover::Found>, String> {
    let http = app.state::<Mon>().http.clone();
    discover::discover(&http).await
}

/// Feed camera frames to `on_frame` until it returns false. One code path for live view and thumbnails.
/// `id` is a device id (its own camera, or the extra one when it has none) or `<device id>#2` (the extra camera).
async fn camera(app: &AppHandle, id: &str, live: bool, on_frame: impl FnMut(Vec<u8>) -> bool) -> Result<(), String> {
    let mon = app.state::<Mon>();
    let (id, extra) = id.strip_suffix("#2").map_or((id, false), |d| (d, true));
    let dev = mon.devices.lock().unwrap().iter().find(|d| d.id() == id).cloned().ok_or("unknown device")?;
    if extra || !dev.builtin_cam() {
        let cam = dev.cam().cloned().ok_or("no camera")?;
        let pass = get_secret(&cam_key(id)).unwrap_or_default();
        return cams::stream(&mon.http, &cam, &pass, live, on_frame).await;
    }
    let secret = get_secret(&device_key(id));
    match dev {
        Device::Bambu { host, .. } => printers::bambu_camera(&host, &secret.unwrap_or_default(), on_frame).await.map_err(|e| e.to_string()),
        Device::Moonraker { url, .. } => printers::moonraker_camera(&mon.http, &url, secret.as_deref(), live, on_frame).await,
        Device::Grbl { camera_url: Some(u), .. } => {
            printers::http_camera(&mon.http, reqwest::Url::parse(&u).map_err(|e| e.to_string())?, printers::GENTLE_SNAPSHOTS, on_frame).await
        }
        Device::Grbl { camera_url: None, .. } | Device::Sender { .. } => Err("no camera".into()),
    }
}

/// One JPEG for the dashboard thumbnail.
#[tauri::command]
async fn snapshot(app: AppHandle, id: String) -> Result<Response, String> {
    grab(&app, &id).await.map(Response::new)
}

/// One camera frame (JPEG), 10 s max, from the machine's photo camera: its own, or the extra one when
/// it has none or that one is ticked for photos.
async fn grab(app: &AppHandle, id: &str) -> Result<Vec<u8>, String> {
    let extra = {
        let mon = app.state::<Mon>();
        let devs = mon.devices.lock().unwrap();
        devs.iter().find(|d| d.id() == id).is_some_and(|d| d.cam().is_some_and(|c| c.photos || !d.builtin_cam()))
    };
    let id = if extra { format!("{id}#2") } else { id.to_string() };
    let mut jpg = None;
    let cam = camera(app, &id, false, |f| { jpg = Some(f); false });
    tokio::time::timeout(std::time::Duration::from_secs(10), cam).await.map_err(|_| "camera timed out")??;
    jpg.ok_or_else(|| "no frame".into())
}

/// Streams JPEG frames to the UI over a channel until camera_stop (or the UI drops the channel).
const CAM_RETRIES: u32 = 5;
/// Minimum gap between giving up and a manual retry.
const CAM_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(15);

#[tauri::command]
fn camera_start(app: AppHandle, id: String, frames: Channel<Response>) -> Result<(), String> {
    if let Some(t) = app.state::<Mon>().cam_failed.lock().unwrap().get(&id) {
        let left = CAM_COOLDOWN.saturating_sub(t.elapsed()).as_secs();
        if left > 0 {
            return Err(format!("camera: wait {left}s before retrying"));
        }
    }
    let (a, cid) = (app.clone(), id.clone());
    let task = spawn(async move {
        // Retry dropped connections (e.g. "Connection reset by peer" when the P1S is busy with another viewer)
        // with backoff 2, 4, 8, 16, 30 s, then give up and let the user retry by hand.
        let mut attempt = 0;
        loop {
            let mut got = false;
            let res = camera(&a, &cid, true, |jpg| { got = true; frames.send(Response::new(jpg)).is_ok() }).await;
            let Err(error) = res else { return }; // Ok = the UI closed the feed
            attempt = if got { 1 } else { attempt + 1 }; // a stream that worked earns a fresh set of retries
            if error == "no camera" || attempt > CAM_RETRIES {
                a.state::<Mon>().cam_failed.lock().unwrap().insert(cid.clone(), std::time::Instant::now());
                let _ = a.emit("camera_error", serde_json::json!({ "id": cid, "error": error, "cooldown": CAM_COOLDOWN.as_secs() }));
                return;
            }
            let wait = (1u64 << attempt).min(30);
            let _ = a.emit("camera_retry", serde_json::json!({ "id": cid, "error": error, "attempt": attempt, "of": CAM_RETRIES, "wait": wait }));
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        }
    });
    if let Some(old) = app.state::<Mon>().cams.lock().unwrap().insert(id, task) {
        old.abort();
    }
    Ok(())
}

/// WebRTC signaling relay for camera-streamer webcams (Klipper/Fluidd, e.g. the Snapmaker U1).
#[tauri::command]
async fn webrtc_signal(app: AppHandle, id: String, mut body: serde_json::Value) -> Result<serde_json::Value, String> {
    let mon = app.state::<Mon>();
    let dev = mon.devices.lock().unwrap().iter().find(|d| d.id() == id).cloned().ok_or("unknown device")?;
    let Device::Moonraker { url, .. } = dev else { return Err("webcam isn't WebRTC".into()) };
    if body["type"] == "request" {
        body["iceServers"] = serde_json::json!([]); // LAN only: no public STUN server
    }
    printers::moonraker_webrtc(&mon.http, &url, get_secret(&device_key(&id)).as_deref(), &body).await
}

/// Add, change or remove (None) a machine's extra camera. `password`: None keeps the stored one.
#[tauri::command]
fn set_camera(app: AppHandle, id: String, cam: Option<cams::Cam>, password: Option<String>) -> Result<Device, String> {
    let cam = cam.map(|mut c| {
        (c.url, c.user) = (c.url.trim().to_string(), c.user.trim().to_string());
        c
    });
    if let Some(c) = &cam {
        cams::validate(c)?;
    }
    let mon = app.state::<Mon>();
    let dev = {
        let mut devs = mon.devices.lock().unwrap();
        let d = devs.iter_mut().find(|d| d.id() == id).ok_or("unknown device")?;
        if let Some(old) = d.cam() {
            cams::forget(old);
        }
        *d.cam_mut() = cam.clone();
        d.clone()
    };
    save(&app)?;
    match (&cam, password) {
        (None, _) => set_secret(&cam_key(&id), None)?,
        (Some(_), Some(p)) => set_secret(&cam_key(&id), Some(&p))?,
        (Some(_), None) => {}
    }
    for key in [format!("{id}#2"), id.clone()] {
        mon.cam_failed.lock().unwrap().remove(&key);
    }
    if let Some(t) = mon.cams.lock().unwrap().remove(&format!("{id}#2")) {
        t.abort(); // restart with the new settings
    }
    Ok(dev)
}

/// ONVIF cameras on the LAN (WS-Discovery, ~3 s).
#[tauri::command]
async fn find_cameras() -> Result<Vec<cams::FoundCam>, String> {
    cams::discover().await
}

/// Whether RTSP can be decoded (the bundled ffmpeg is there).
#[tauri::command]
fn ffmpeg_available() -> bool {
    cams::ffmpeg().is_some()
}

#[tauri::command]
fn camera_stop(mon: State<Mon>, id: String) {
    if let Some(t) = mon.cams.lock().unwrap().remove(&id) {
        t.abort();
    }
}

#[tauri::command]
async fn control(app: AppHandle, id: String, action: printers::Action) -> Result<(), String> {
    let mon = app.state::<Mon>();
    let dev = mon.devices.lock().unwrap().iter().find(|d| d.id() == id).cloned().ok_or("unknown device")?;
    let st = mon.statuses.lock().unwrap().get(&id).cloned().unwrap_or_default();
    if !st.online {
        return Err("device is offline".into()); // don't queue commands to replay on reconnect
    }
    if let Device::Sender { app, .. } = &dev {
        return Err(format!("Control it from {}: MakerMon only watches machines a sender runs", app.label()));
    }
    printers::check(&action, &st.state)?;
    match dev {
        Device::Moonraker { url, .. } => {
            let key = get_secret(&device_key(&id));
            printers::moonraker_control(&mon.http, &url, key.as_deref(), &action).await
        }
        Device::Sender { .. } => Err("watch only".into()),
        Device::Bambu { .. } | Device::Grbl { .. } => match mon.ctl.lock().unwrap().get(&id).ok_or("not connected")? {
            Ctl::Bambu { client, serial } => printers::bambu_send(client, serial, &action),
            Ctl::Grbl(tx) => tx.send(printers::grbl_bytes(&action)?).map_err(|_| "not connected".into()),
        },
    }
}

#[tauri::command]
fn notifier_kinds() -> Vec<notifiers::Kind> {
    notifiers::kinds()
}

#[tauri::command]
fn notify_errors(mon: State<Mon>) -> HashMap<String, String> {
    mon.notify_errors.lock().unwrap().clone()
}

/// Adds (empty id) or updates a notification service. Empty secret fields keep the stored value, so editing
/// doesn't mean retyping tokens. Returns the services.
#[tauri::command]
fn save_notifier(app: AppHandle, mut notifier: notifiers::Notifier, secrets: HashMap<String, String>) -> Result<Vec<notifiers::Notifier>, String> {
    if notifier.id.is_empty() {
        notifier.id = format!("{:x}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    }
    let key = notify_key(&notifier.id);
    let mut merged: HashMap<String, String> = get_secret(&key).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
    // ponytail: an optional secret (e.g. an ntfy token) can't be cleared by editing; remove and re-add the service.
    merged.extend(secrets.into_iter().filter(|(_, v)| !v.trim().is_empty()).map(|(k, v)| (k, v.trim().to_string())));
    notifiers::validate(&mut notifier, &mut merged)?;
    let json = serde_json::to_string(&merged).unwrap();
    set_secret(&key, if merged.is_empty() { None } else { Some(json.as_str()) })?;
    let mon = app.state::<Mon>();
    let mut s = mon.settings.lock().unwrap();
    match s.notifiers.iter_mut().find(|n| n.id == notifier.id) {
        Some(n) => *n = notifier,
        None => s.notifiers.push(notifier),
    }
    write_settings(&app, &s)?;
    Ok(s.notifiers.clone())
}

#[tauri::command]
fn remove_notifier(app: AppHandle, id: String) -> Result<Vec<notifiers::Notifier>, String> {
    let mon = app.state::<Mon>();
    let list = {
        let mut s = mon.settings.lock().unwrap();
        s.notifiers.retain(|n| n.id != id);
        write_settings(&app, &s)?;
        s.notifiers.clone()
    };
    mon.notify_errors.lock().unwrap().remove(&id);
    set_secret(&notify_key(&id), None)?;
    Ok(list)
}

/// Sends a test through one service, whatever its switches say.
#[tauri::command]
async fn test_notifier(app: AppHandle, id: String) -> Result<(), String> {
    let n = app.state::<Mon>().settings.lock().unwrap().notifiers.iter().find(|n| n.id == id).cloned().ok_or("that service no longer exists")?;
    deliver(&app, &n, "MakerMon test", &format!("{} notifications are working", n.name), "test", None).await
}

#[tauri::command]
fn get_settings(app: AppHandle, mon: State<Mon>) -> Settings {
    let mut s = mon.settings.lock().unwrap().clone();
    // The user may have removed the login item in System Settings / Task Manager: report what the OS says.
    s.autostart = app.autolaunch().is_enabled().unwrap_or(s.autostart);
    s
}

fn check_settings(s: &Settings) -> Result<(), String> {
    if s.milestones.iter().any(|&m| m == 0 || m > 100) {
        return Err("milestones must be between 1 and 100".into());
    }
    if s.bed_cool > 60 || s.stall_min > 1440 {
        return Err("bed cool-down is 0-60 °C, stall time 0-1440 min".into());
    }
    if matches!(s.sender_stall_s, 1..10 | 3601..) {
        return Err("sender stall time is 10-3600 s (0 turns it off)".into());
    }
    Ok(())
}

#[tauri::command]
fn set_settings(app: AppHandle, mut settings: Settings) -> Result<(), String> {
    check_settings(&settings)?;
    settings.milestones.sort_unstable();
    settings.milestones.dedup();
    let al = app.autolaunch();
    if al.is_enabled().ok() != Some(settings.autostart) {
        let r = if settings.autostart { al.enable() } else { al.disable() };
        r.map_err(|e| format!("start on login: {e}"))?;
    }
    {
        let mon = app.state::<Mon>();
        let cur = mon.settings.lock().unwrap();
        settings.notified_release = cur.notified_release.clone(); // backend-owned
        settings.notifiers = cur.notifiers.clone(); // changed through save_notifier / remove_notifier
    }
    write_settings(&app, &settings)?;
    let (tray, dock) = (settings.tray, settings.hide_dock);
    let was = std::mem::replace(&mut *app.state::<Mon>().settings.lock().unwrap(), settings);
    if (was.tray, was.hide_dock) != (tray, dock) {
        tray::apply(&app, tray);
    }
    Ok(())
}

#[tauri::command]
fn get_shop(mon: State<Mon>) -> HashMap<String, shop::Shop> {
    mon.shop.lock().unwrap().clone()
}

/// Saves a device's tasks, macros and plug rules. Run hours are counted here, so the UI's copy is only used with `set_hours`.
#[tauri::command]
fn set_shop(app: AppHandle, id: String, mut shop: shop::Shop, set_hours: bool) -> Result<(), String> {
    shop::validate(&shop)?;
    if !(shop.hours >= 0.0) {
        return Err("run hours can't be negative".into());
    }
    {
        let mon = app.state::<Mon>();
        let mut shops = mon.shop.lock().unwrap();
        if !set_hours {
            shop.hours = shops.get(&id).map_or(0.0, |s| s.hours);
        }
        shops.insert(id, shop);
    }
    save_shop(&app)
}

fn read_history(app: &AppHandle) -> Result<Vec<shop::Job>, String> {
    match std::fs::read_to_string(history_path(app)?) {
        Ok(s) => Ok(s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()), // a torn last line is skipped
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.to_string()),
    }
}

#[tauri::command]
fn history(app: AppHandle) -> Result<Vec<shop::Job>, String> {
    read_history(&app)
}

#[tauri::command]
fn clear_history(app: AppHandle) -> Result<(), String> {
    match std::fs::remove_file(history_path(&app)?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

/// Writes makermon-history.csv to the Downloads folder and returns its path.
#[tauri::command]
fn export_history(app: AppHandle) -> Result<String, String> {
    let path = app.path().download_dir().map_err(|e| e.to_string())?.join("makermon-history.csv");
    std::fs::write(&path, shop::csv(&read_history(&app)?)).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

#[tauri::command]
fn projects(app: AppHandle) -> ProjectsView {
    projects_view(&app)
}

/// Creates (no id) or updates a project. `list`: one file per line, optionally with qty, parts per job and
/// done, separated by tabs or commas (a paste from a spreadsheet works).
#[tauri::command]
fn save_project(app: AppHandle, id: Option<String>, name: String, list: String, active: bool) -> Result<ProjectsView, String> {
    let parts = projects::parse(&list)?;
    let mon = app.state::<Mon>();
    let (pid, linked) = {
        let mut ps = mon.projects.lock().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let mut next = match &id {
            Some(id) => ps.iter().find(|p| &p.id == id).cloned().ok_or("that project no longer exists")?,
            None => projects::Project { id: format!("{:x}", now.as_nanos()), name: String::new(), created: now.as_secs(), active: true, parts: vec![], sheet: None },
        };
        // ponytail: a job finishing while the list is open for editing has its count overwritten by the form's.
        (next.name, next.parts, next.active) = (name.trim().to_string(), parts, active);
        projects::validate(&next)?;
        let r = (next.id.clone(), next.sheet.is_some());
        match ps.iter_mut().find(|p| p.id == next.id) {
            Some(p) => *p = next,
            None => ps.push(next),
        }
        r
    };
    save_projects(&app)?;
    if linked {
        queue_sheet(&app, &pid, None);
    }
    projects_changed(&app);
    Ok(projects_view(&app))
}

#[tauri::command]
fn remove_project(app: AppHandle, id: String) -> Result<ProjectsView, String> {
    let mon = app.state::<Mon>();
    mon.projects.lock().unwrap().retain(|p| p.id != id);
    save_projects(&app)?;
    mon.outbox.lock().unwrap().retain(|o| o.project != id);
    save_outbox(&app);
    mon.sheets.lock().unwrap().remove(&id);
    set_secret(&sheet_key(&id), None)?;
    projects_changed(&app);
    Ok(projects_view(&app))
}

/// The Apps Script for the project's sheet, with its secret (made on first use, kept until the project is removed).
#[tauri::command]
fn sheet_script(id: String) -> Result<String, String> {
    let key = sheet_key(&id);
    let secret = match get_secret(&key) {
        Some(s) => s,
        None => {
            let s = cams::hex(&cams::random::<16>());
            set_secret(&key, Some(&s))?;
            s
        }
    };
    Ok(projects::script(&secret))
}

/// Links (after a test post that also fills the progress tab) or, with no URL, unlinks the project's sheet.
#[tauri::command]
async fn link_sheet(app: AppHandle, id: String, url: Option<String>) -> Result<ProjectsView, String> {
    let mon = app.state::<Mon>().inner();
    let mut p = mon.projects.lock().unwrap().iter().find(|p| p.id == id).cloned().ok_or("that project no longer exists")?;
    let url = url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
    let mut state = SheetState::default();
    if let Some(u) = &url {
        projects::check_url(u)?;
        p.sheet = Some(u.clone());
        let name = post_sheet(&mon.http, &p, None).await?;
        state = SheetState { name: Some(name), error: None, sent: Some(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()) };
    }
    if let Some(x) = mon.projects.lock().unwrap().iter_mut().find(|x| x.id == id) {
        x.sheet = url.clone();
    }
    save_projects(&app)?;
    if url.is_some() {
        mon.sheets.lock().unwrap().insert(id.clone(), state);
        mon.outbox_wake.notify_one(); // rows that waited for a fixed link
    } else {
        mon.sheets.lock().unwrap().remove(&id);
        mon.outbox.lock().unwrap().retain(|o| o.project != id);
        save_outbox(&app);
    }
    projects_changed(&app);
    Ok(projects_view(&app))
}

/// Switches the plug now. Ok: what it answered and how long that took, shown under the test button.
#[tauri::command]
async fn test_plug(app: AppHandle, plug: shop::Plug) -> Result<String, String> {
    let t = std::time::Instant::now();
    let answer = fire(&app.state::<Mon>().http, &plug).await?;
    Ok(format!("answered in {} ms: {answer}", t.elapsed().as_millis()))
}

#[tauri::command]
async fn test_notify(app: AppHandle) -> Result<(), String> {
    let (title, body) = ("MakerMon test", "Notifications are working");
    app.notification().builder().title(title).body(body).show().map_err(|e| e.to_string())?;
    let targets: Vec<notifiers::Notifier> = app.state::<Mon>().settings.lock().unwrap().notifiers.iter().filter(|n| n.enabled).cloned().collect();
    let mut errors = vec![];
    for n in &targets {
        if let Err(e) = deliver(&app, n, title, body, "test", None).await {
            errors.push(e);
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, None))
        .manage(Mon::default())
        .setup(|app| {
            let h = app.handle().clone();
            // macOS App Nap throttles timers of apps without a visible window, which would delay alerts while
            // MakerMon sits in the tray. Declaring ongoing user-requested work opts out; idle system sleep is still allowed.
            #[cfg(target_os = "macos")]
            {
                use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
                let reason = NSString::from_str("Watching machines for job alerts");
                std::mem::forget(NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep, &reason));
            }
            // A corrupt file must fail loudly, not be silently replaced by an empty list on next save.
            let devices: Vec<Device> = match std::fs::read_to_string(devices_path(&h)?) {
                Ok(s) => serde_json::from_str(&s)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
                Err(e) => return Err(e.into()),
            };
            match std::fs::read_to_string(settings_path(&h)?) {
                Ok(s) => *h.state::<Mon>().settings.lock().unwrap() = serde_json::from_str(&s)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            match std::fs::read_to_string(shop_path(&h)?) {
                Ok(s) => {
                    let shops = serde_json::from_str(&s)?;
                    *h.state::<Mon>().shop.lock().unwrap() = shops;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            // Jobs that were running when MakerMon last stopped. A bad file only costs those jobs, so it doesn't block startup.
            match std::fs::read_to_string(jobs_path(&h)?) {
                Ok(s) => match serde_json::from_str(&s) {
                    Ok(jobs) => *h.state::<Mon>().jobs.lock().unwrap() = jobs,
                    Err(e) => eprintln!("jobs.json ignored: {e}"),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("jobs.json: {e}"),
            }
            match std::fs::read_to_string(projects_path(&h)?) {
                Ok(s) => *h.state::<Mon>().projects.lock().unwrap() = serde_json::from_str(&s)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            match std::fs::read_to_string(outbox_path(&h)?) {
                Ok(s) => match serde_json::from_str(&s) {
                    Ok(o) => *h.state::<Mon>().outbox.lock().unwrap() = o,
                    Err(e) => eprintln!("sheet_outbox.json ignored: {e}"),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("sheet_outbox.json: {e}"),
            }
            let cache = h.path().app_cache_dir()?.join("bambu_codes.json");
            spawn(codes::load_bambu(h.state::<Mon>().http.clone(), cache));
            let legacy: Vec<String> = std::iter::once(DISCORD.to_string()).chain(devices.iter().map(|d| device_key(d.id()))).collect();
            load_secrets(&legacy); // before any monitor starts: the one Keychain read
            migrate_discord(&h);
            for d in &devices {
                start(&h, d.clone());
            }
            *h.state::<Mon>().devices.lock().unwrap() = devices;
            tray::create(&h)?;
            spawn(update_loop(h.clone()));
            spawn(sheet_loop(h.clone())); // after load_secrets: it needs the sheet secrets
            // The window starts invisible (tauri.conf.json), so "start minimized" never flashes it on screen.
            let s = h.state::<Mon>().settings.lock().unwrap().clone();
            match (s.start_minimized, s.tray) {
                (false, _) => tray::show(&h),
                (true, true) => tray::hide(&h),
                (true, false) => {
                    if let Some(w) = h.get_webview_window("main") {
                        w.show()?;
                        w.minimize()?;
                    }
                }
            }
            Ok(())
        })
        .on_window_event(|w, e| {
            // Close-to-tray: the close button hides the window; Quit lives in the tray menu.
            match e {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    let s = w.state::<Mon>().settings.lock().unwrap().clone();
                    if s.tray && s.close_to_tray {
                        api.prevent_close();
                        tray::hide(w.app_handle());
                    }
                }
                // Covers minimize, the Dock icon, Cmd+Tab: keep the tray's Show/Hide label right.
                tauri::WindowEvent::Focused(_) => tray::refresh(w.app_handle()),
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_devices, statuses, add_device, update_device, retry_device, remove_device, discover,
            control, snapshot, camera_start, camera_stop, webrtc_signal, test_notify, notifier_kinds, notify_errors, save_notifier, remove_notifier, test_notifier,
            get_settings, set_settings, get_shop, set_shop, test_plug, update_info, open_release, check_now, history, clear_history, export_history,
            set_camera, find_cameras, ffmpeg_available, projects, save_project, remove_project, sheet_script, link_sheet
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|_app, _e| {
            // macOS: clicking the Dock icon brings a hidden (closed-to-tray) window back.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _e {
                tray::show(_app);
            }
        });
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert!(super::newer("v0.2.0", "0.1.9"));
        assert!(super::newer("v1.0.0", "0.10.0"));
        assert!(!super::newer("v0.1.0", "0.1.0"));
        assert!(!super::newer("v0.1.0-beta", "0.1.0"));
    }

    #[test]
    fn device_checks() {
        use super::{check_device, Device};
        let cnc = |host: &str, port, camera_url: Option<&str>| Device::Grbl {
            id: "c".into(), name: "3030".into(), host: host.into(), port, udp: false,
            camera_url: camera_url.map(Into::into), fluidnc: false, cam: None,
        };
        let mut d = cnc(" 10.1.0.217 ", 10086, Some("  "));
        assert!(check_device(&mut d, false).is_ok());
        assert!(matches!(&d, Device::Grbl { host, port: 10086, camera_url: None, .. } if host == "10.1.0.217"));
        assert!(check_device(&mut cnc("10.1.0.217", 0, None), false).is_err());
        assert!(check_device(&mut cnc("  ", 23, None), false).is_err());
        assert!(check_device(&mut cnc("h", 23, Some("not a url")), false).is_err());
        let bambu = || Device::Bambu { id: "b".into(), name: "P1S".into(), host: "10.1.0.8".into(), serial: "01S00A".into(), cam: None };
        assert!(check_device(&mut bambu(), false).is_err()); // no access code given or stored
        assert!(check_device(&mut bambu(), true).is_ok());
        let mut k = Device::Moonraker { id: "k".into(), name: "U1".into(), url: " http://10.1.0.9:7125 ".into(), cam: None };
        assert!(check_device(&mut k, false).is_ok());
        assert!(matches!(&k, Device::Moonraker { url, .. } if url == "http://10.1.0.9:7125"));
        let mut bad = Device::Moonraker { id: "k".into(), name: "U1".into(), url: "10.1.0.9".into(), cam: None };
        assert!(check_device(&mut bad, false).is_err());
        let sender = |url: &str, user: Option<&str>| Device::Sender {
            id: "s".into(), name: "3030".into(), app: super::senders::App::Cncjs, url: url.into(), user: user.map(Into::into), machine: Some(" 10.1.0.217 ".into()), cam: None,
        };
        let mut s = sender(" http://10.1.0.20:8000/ ", Some("  "));
        assert!(check_device(&mut s, false).is_ok());
        assert!(matches!(&s, Device::Sender { url, user: None, machine: Some(m), .. } if url == "http://10.1.0.20:8000" && m == "10.1.0.217"));
        assert!(check_device(&mut sender("10.1.0.20:8000", None), false).is_err());
        assert!(check_device(&mut sender("http://", None), false).is_err());
        // devices.json shape the UI sends
        let d: Device = serde_json::from_str(r#"{"kind":"sender","id":"","name":"3030","app":"gsender","url":"http://10.1.0.20:8000"}"#).unwrap();
        assert!(matches!(d, Device::Sender { app: super::senders::App::Gsender, user: None, .. }));
    }

    #[test]
    fn alert_events() {
        use super::Ev;
        for v in ["finished", "failed", "was cancelled", "paused", "raised an alarm"] {
            assert!(Ev::from_verb(v).is_some(), "{v}"); // every printers::transition verb maps to a switch
        }
        let some: super::notifiers::Events = serde_json::from_str(r#"{"paused":false}"#).unwrap();
        assert!(!Ev::Paused.on(&some) && Ev::Failed.on(&some));
        // settings.json from before notification services: the Discord switches are read for the move
        let old: super::Settings = serde_json::from_str(r#"{"discord":false,"discord_events":{"stuck":false}}"#).unwrap();
        assert_eq!(old.discord, Some(false));
        assert!(!old.discord_events.as_ref().unwrap().stuck);
        assert!(!serde_json::to_string(&old).unwrap().contains("discord")); // and never written back
    }

    #[test]
    fn stall_alert_names_the_line() {
        let at = |line, sent| super::printers::LineAt { line, sent, total: 144814 };
        assert_eq!(super::stall_text(&at(76590, 76590), Some("brake.nc")),
            "Stopped at line 76590 of 144814, though still shown as running. Check the controller's connection. · brake.nc");
        assert!(super::stall_text(&at(76590, 76594), None).contains("line 76590 of 144814 (4 more sent, never acknowledged)"));
        let pause = |at, reason: Option<&str>| super::printers::Pause { at, reason: reason.map(Into::into) };
        assert_eq!(super::pause_text(&pause(Some(at(76580, 76580)), Some("error:2 (Bad number format)")), Some("brake.nc")),
            "Paused at line 76580 of 144814: error:2 (Bad number format) · brake.nc");
        assert_eq!(super::pause_text(&pause(None, Some("M6 tool change")), None), "Paused: M6 tool change");
    }

    #[test]
    fn settings_ranges() {
        let with = |sender_stall_s| super::check_settings(&super::Settings { sender_stall_s, ..Default::default() });
        assert!(with(0).is_ok() && with(10).is_ok() && with(3600).is_ok()); // 0 = off
        assert!(with(5).is_err() && with(3601).is_err());
        assert!(super::check_settings(&super::Settings { milestones: vec![0], ..Default::default() }).is_err());
    }

    #[test]
    fn secret_chunks() {
        let s = "é".repeat(super::CHUNK.min(5000) + 7);
        let parts = super::chunks(&s);
        assert_eq!(parts.concat(), s);
        assert!(parts.iter().all(|p| p.encode_utf16().count() <= super::CHUNK));
        assert_eq!(super::chunks(""), [""]);
    }

    #[test]
    fn atomic_write_replaces_whole_file() {
        let dir = std::env::temp_dir().join(format!("makermon-atomic-{}", std::process::id()));
        let path = dir.join("sub").join("devices.json");
        super::write_atomic(&path, b"[1,2,3]").unwrap(); // creates the folder
        super::write_atomic(&path, b"[]").unwrap(); // a shorter file leaves no tail of the old one
        assert_eq!(std::fs::read(&path).unwrap(), b"[]");
        assert!(!path.with_extension("tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
