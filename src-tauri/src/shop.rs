//! Per-device workshop extras, saved in shop.json: run hours with maintenance reminders, macro buttons,
//! and smart-plug rules (dust collector on when a job starts, power off on an alarm, …).

use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::printers::Status;

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Shop {
    /// Hours spent running a job (printing / CNC running; paused time doesn't count).
    pub hours: f64,
    pub tasks: Vec<Task>,
    pub macros: Vec<Macro>,
    pub plugs: Vec<Plug>,
}

/// "lube rails every 200 h": due once `hours - last >= every`.
#[derive(Serialize, Deserialize, Clone)]
pub struct Task {
    pub name: String,
    pub every: f64,
    pub last: f64,
}

/// A named button that sends G-code lines one at a time (each line goes through printers::check).
#[derive(Serialize, Deserialize, Clone)]
pub struct Macro {
    pub name: String,
    pub gcode: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Plug {
    pub event: Event,
    pub kind: PlugKind,
    /// IP/hostname of the plug, or the full URL for `Url`.
    pub host: String,
    pub on: bool,
    /// Seconds to wait first, e.g. let the dust collector run on after the job. Skipped if the job state flipped back meanwhile.
    #[serde(default)]
    pub delay: u32,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    Start,
    /// Any job end: finished, cancelled, failed or alarm.
    End,
    /// A running job failed or the CNC alarmed.
    Alarm,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum PlugKind {
    /// Shelly Gen2/3/4, Plus, Pro (RPC API)
    Shelly,
    /// Shelly Gen1
    Shelly1,
    Tasmota,
    /// TP-Link Kasa plugs that switch without a login (HS103, HS105, EP10, KP115, KP125): local protocol on TCP
    /// 9999. Tapo plugs and the Matter "M" models need the TP-Link account and are not supported.
    Kasa,
    /// WiZ plugs (also sold as Philips "connected by WiZ"): JSON over UDP 38899. Needs "Allow local
    /// communication" turned on in the WiZ app; no login.
    Wiz,
    /// Any URL fetched with GET (e.g. a Home Assistant webhook with GET allowed)
    Url,
}

fn job(s: &str) -> bool {
    matches!(s, "printing" | "paused")
}

/// Plug events for one status change. Alarm needs a running job before it: GRBL boots in Alarm until homed.
pub fn events(prev: &str, new: &str) -> Vec<Event> {
    let mut out = vec![];
    if prev == new {
        return out;
    }
    if new == "printing" && !job(prev) {
        out.push(Event::Start);
    }
    if job(prev) && !job(new) {
        out.push(Event::End);
        if matches!(new, "failed" | "alarm") {
            out.push(Event::Alarm);
        }
    }
    out
}

/// Is the device still in the state the event was about? Delayed rules re-check this before firing.
pub fn still(event: Event, state: &str) -> bool {
    match event {
        Event::Start => job(state),
        Event::End | Event::Alarm => !job(state),
    }
}

/// The plug's address as typed: just an IP or hostname, no scheme or path.
pub fn host(p: &Plug) -> Result<&str, String> {
    let h = p.host.trim();
    if h.is_empty() || h.contains(['/', '?', '#', ' ', '@']) {
        return Err("plug host: just the IP or hostname, e.g. 192.168.1.40".into());
    }
    Ok(h)
}

// ponytail: relay/switch 0 only; other channels or brands go through the Url kind.
pub fn url(p: &Plug) -> Result<String, String> {
    let h = p.host.trim();
    if matches!(p.kind, PlugKind::Url) {
        return if h.starts_with("http://") || h.starts_with("https://") { Ok(h.into()) } else { Err("plug URL must start with http://".into()) };
    }
    let h = host(p)?;
    Ok(match p.kind {
        PlugKind::Shelly => format!("http://{h}/rpc/Switch.Set?id=0&on={}", p.on),
        PlugKind::Shelly1 => format!("http://{h}/relay/0?turn={}", if p.on { "on" } else { "off" }),
        PlugKind::Tasmota => format!("http://{h}/cm?cmnd=Power%20{}", if p.on { "On" } else { "Off" }),
        PlugKind::Kasa => return Err("Kasa plugs don't use a URL".into()),
        PlugKind::Wiz => return Err("WiZ plugs don't use a URL".into()),
        PlugKind::Url => unreachable!(),
    })
}

/// Where to connect: Kasa always listens on 9999, so a port in the address is a mistake.
pub fn kasa_addr(p: &Plug) -> Result<String, String> {
    let h = host(p)?;
    if h.contains(':') {
        return Err("Kasa plug: just the IP, without a port, e.g. 192.168.1.40".into());
    }
    Ok(format!("{h}:9999"))
}

/// Kasa's local protocol scrambles each byte with the previous scrambled byte, starting from 171. It hides
/// nothing; it's simply the format the plug expects.
fn kasa_xor(data: &[u8], scrambling: bool) -> Vec<u8> {
    let mut key = 171u8;
    data.iter()
        .map(|&b| {
            let out = key ^ b;
            key = if scrambling { out } else { b };
            out
        })
        .collect()
}

/// One request as sent over TCP: 4-byte big-endian length, then the scrambled JSON.
pub fn kasa_request(on: bool) -> Vec<u8> {
    let body = format!(r#"{{"system":{{"set_relay_state":{{"state":{}}}}}}}"#, u8::from(on));
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend(kasa_xor(body.as_bytes(), true));
    out
}

/// Checks the plug's reply (scrambled JSON, length prefix already removed): `err_code` 0 means it switched.
/// Returns the reply, unscrambled, for the test button.
pub fn kasa_reply(data: &[u8]) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_slice(&kasa_xor(data, false)).map_err(|_| "Kasa plug sent an answer it couldn't read".to_string())?;
    match v.pointer("/system/set_relay_state/err_code").and_then(serde_json::Value::as_i64) {
        Some(0) => Ok(v.to_string()),
        Some(code) => Err(format!("Kasa plug refused (error {code})")),
        None => Err("Kasa plug didn't confirm the switch".into()),
    }
}

/// Where to send: WiZ always listens on UDP 38899, so a port in the address is a mistake.
pub fn wiz_addr(p: &Plug) -> Result<String, String> {
    let h = host(p)?;
    if h.contains(':') {
        return Err("WiZ plug: just the IP, without a port, e.g. 192.168.1.40".into());
    }
    Ok(format!("{h}:38899"))
}

pub fn wiz_request(on: bool) -> String {
    format!(r#"{{"method":"setState","params":{{"state":{on}}}}}"#)
}

/// Checks the plug's reply: `{"method":"setState","result":{"success":true}}` means it switched. Returns the
/// reply for the test button.
pub fn wiz_reply(data: &[u8]) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_slice(data).map_err(|_| "WiZ plug sent an answer it couldn't read".to_string())?;
    if let Some(e) = v.get("error") {
        return Err(format!("WiZ plug refused ({})", e.get("message").and_then(serde_json::Value::as_str).unwrap_or("error")));
    }
    match v.pointer("/result/success").and_then(serde_json::Value::as_bool) {
        Some(true) => Ok(v.to_string()),
        _ => Err("WiZ plug didn't confirm the switch".into()),
    }
}

/// An HTTP plug's answer for the test button: the status, then the start of the body on one line.
pub fn http_answer(status: &str, body: &str) -> String {
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    match body.chars().count() {
        0 => format!("HTTP {status}"),
        n if n > 200 => format!("HTTP {status} · {}…", body.chars().take(200).collect::<String>()),
        _ => format!("HTTP {status} · {body}"),
    }
}

/// Add run time; returns the tasks that just became due.
pub fn tick(shop: &mut Shop, dh: f64) -> Vec<String> {
    let before = shop.hours;
    shop.hours += dh;
    shop.tasks.iter().filter(|t| t.every > 0.0 && before - t.last < t.every && shop.hours - t.last >= t.every).map(|t| t.name.clone()).collect()
}

pub fn validate(s: &Shop) -> Result<(), String> {
    if s.tasks.iter().any(|t| t.name.trim().is_empty() || !(t.every > 0.0)) {
        return Err("maintenance tasks need a name and an interval in hours".into());
    }
    if s.macros.iter().any(|m| m.name.trim().is_empty() || m.gcode.trim().is_empty()) {
        return Err("macros need a name and G-code".into());
    }
    s.plugs.iter().try_for_each(check)
}

/// Is the plug's address usable for its kind?
pub fn check(p: &Plug) -> Result<(), String> {
    match p.kind {
        PlugKind::Kasa => kasa_addr(p).map(drop),
        PlugKind::Wiz => wiz_addr(p).map(drop),
        _ => url(p).map(drop),
    }
}

// ---------- job history (history.jsonl, one finished job per line) ----------

#[derive(Serialize, Deserialize, Clone)]
pub struct Job {
    pub device: String,
    /// Device name at the time, so jobs of removed machines still read well.
    pub name: String,
    pub file: String,
    /// Unix seconds.
    pub start: u64,
    pub end: u64,
    /// Time actually running (paused time excluded), from the run-hours counter.
    pub run_s: u64,
    /// done | failed | cancelled | alarm | … (the state the job ended in)
    pub result: String,
    /// MakerMon started mid-job, so `start` and `run_s` only cover the part it saw.
    pub partial: bool,
    /// Id of the project the job was counted for (matched by file name when it ended).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// A job in progress, kept in jobs.json so a restart (power cut, crash, update) picks it back up.
#[derive(Serialize, Deserialize, Clone)]
pub struct Open {
    pub job: Job,
    /// Running seconds counted so far (paused and unseen time excluded).
    pub run: f64,
    /// Unix seconds when the job was last seen running or paused.
    pub seen: u64,
}

/// An open job whose machine stays offline this long is closed as interrupted.
pub const STALE_S: u64 = 24 * 3600;
/// Not seen for longer than this: part of the job went unwatched, so it's marked partial.
const MISSED_S: u64 = 120;

/// Moves a device's open job along by one status. `ran`: running seconds since the previous status.
/// Returns the job to append to history, if one ended (or was lost), and whether a new job started.
/// "interrupted" = MakerMon lost sight of the job and the machine came back without it: power cut, reboot,
/// or a different job already on it. It ends when the job was last seen.
pub fn track(open: &mut Option<Open>, prev: &Status, new: &Status, ran: f64, now: u64) -> (Option<Job>, bool) {
    fn close(o: Open, result: &str, end: u64) -> Job {
        let mut j = o.job;
        j.end = end.max(j.start);
        j.run_s = o.run as u64;
        j.result = result.into();
        j
    }
    let lost = |o: Open| {
        let seen = o.seen;
        close(o, "interrupted", seen)
    };
    if !new.online {
        let stale = open.as_ref().is_some_and(|o| now.saturating_sub(o.seen) > STALE_S);
        return (if stale { open.take().map(lost) } else { None }, false);
    }
    let file = new.file.clone().unwrap_or_default();
    let same = |o: &Open| o.job.file.is_empty() || file.is_empty() || o.job.file == file;
    if job(&new.state) {
        if let Some(o) = open.as_mut().filter(|o| same(o)) {
            o.run += ran;
            if now.saturating_sub(o.seen) > MISSED_S {
                o.job.partial = true; // MakerMon or the machine was away for part of it
            }
            o.seen = now;
            if o.job.file.is_empty() {
                o.job.file = file;
            }
            return (None, false);
        }
        let gone = open.take().map(lost); // a different job is running now
        let saw_start = prev.online && !prev.state.is_empty() && !job(&prev.state);
        let job = Job { device: new.id.clone(), name: new.name.clone(), file, start: now, end: 0, run_s: 0, result: String::new(), partial: !saw_start, project: None };
        *open = Some(Open { job, run: 0.0, seen: now });
        return (gone, true);
    }
    let Some(o) = open.take() else { return (None, false) };
    let watched = prev.online && job(&prev.state) && now.saturating_sub(o.seen) <= MISSED_S;
    let finished = matches!(new.state.as_str(), "done" | "failed" | "cancelled" | "alarm") && same(&o);
    (Some(if watched || finished { close(o, &new.state.clone(), now) } else { lost(o) }), false)
}

pub fn csv(jobs: &[Job]) -> String {
    let q = |s: &str| if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() };
    let mut out = String::from("device,file,start_unix,end_unix,run_minutes,result,partial\n");
    for j in jobs {
        out += &format!("{},{},{},{},{:.1},{},{}\n", q(&j.name), q(&j.file), j.start, j.end, j.run_s as f64 / 60.0, q(&j.result), j.partial);
    }
    out
}

// ---------- "walk away" alerts ----------

/// Per-device memory for the bed cool-down and stall alerts.
#[derive(Default)]
pub struct Watch {
    /// The running job heated the bed (so a cool-down alert makes sense).
    heated: bool,
    /// Job ended with a hot bed: alert once it drops below the threshold.
    cool_armed: bool,
    /// Last progress/layer/position seen while running, and since when it hasn't changed.
    sig: String,
    since: Option<Instant>,
    stall_sent: bool,
}

#[derive(Debug, PartialEq)]
pub enum Alert {
    /// Bed temperature now
    BedCool(f64),
    /// Minutes without progress
    Stalled(u64),
}

/// `bed_cool`: °C to call the part ready (0 = off). Only jobs that heated the bed past it (+5 °C) count, so
/// unheated prints (and CNC jobs, which report no bed) never alert. `stall_min`: minutes without progress (0 = off).
pub fn watch(w: &mut Watch, prev: &Status, new: &Status, now: Instant, bed_cool: u8, stall_min: u16) -> Option<Alert> {
    if !new.online {
        return None;
    }
    let (was, is) = (job(&prev.state), job(&new.state));
    if is && !was {
        *w = Watch::default(); // a new job: forget the last one's bed and progress
    }
    let limit = f64::from(bed_cool);
    if is && new.bed.is_some_and(|b| b > limit + 5.0) {
        w.heated = true;
    }
    if was && !is {
        w.cool_armed = w.heated && bed_cool > 0;
    }
    if w.cool_armed && !is {
        if let Some(b) = new.bed.filter(|&b| b < limit) {
            w.cool_armed = false;
            return Some(Alert::BedCool(b));
        }
    }
    if new.state != "printing" || stall_min == 0 {
        w.since = None;
        return None;
    }
    // Klipper progress moves continuously, Bambu's is whole % (slow on long prints) so the layer counts too,
    // GRBL reports no progress but its position moves while cutting.
    let sig = format!("{:?}{:?}{:?}", new.progress.map(|p| (p * 10.0).round()), new.layer, new.pos);
    match w.since {
        Some(t) if sig == w.sig => {
            let mins = now.duration_since(t).as_secs() / 60;
            if !w.stall_sent && mins >= u64::from(stall_min) {
                w.stall_sent = true;
                return Some(Alert::Stalled(mins));
            }
        }
        _ => {
            w.sig = sig;
            w.since = Some(now);
            w.stall_sent = false;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn walk_away_alerts() {
        let t0 = Instant::now();
        let at = |m: u64| t0 + std::time::Duration::from_secs(m * 60);
        let st = |state: &str, bed: f64, progress: f64| Status { online: true, state: state.into(), bed: Some(bed), progress: Some(progress), ..Default::default() };
        let mut w = Watch::default();
        let run = st("printing", 60.0, 10.0);
        assert_eq!(watch(&mut w, &st("idle", 60.0, 0.0), &run, t0, 35, 30), None);
        assert_eq!(watch(&mut w, &run, &run, at(29), 35, 30), None);
        assert_eq!(watch(&mut w, &run, &run, at(31), 35, 30), Some(Alert::Stalled(31)));
        assert_eq!(watch(&mut w, &run, &run, at(90), 35, 30), None); // once per stall
        let done = st("done", 50.0, 100.0);
        assert_eq!(watch(&mut w, &run, &done, at(91), 35, 30), None);
        assert_eq!(watch(&mut w, &done, &st("done", 34.0, 100.0), at(100), 35, 30), Some(Alert::BedCool(34.0)));
        assert_eq!(watch(&mut w, &done, &st("done", 30.0, 100.0), at(101), 35, 30), None); // once

        // Unheated bed (e.g. PLA on a cold plate): no cool-down alert.
        let mut w = Watch::default();
        let cold = st("printing", 25.0, 10.0);
        watch(&mut w, &st("idle", 25.0, 0.0), &cold, t0, 35, 30);
        assert_eq!(watch(&mut w, &cold, &st("done", 24.0, 100.0), at(5), 35, 30), None);
    }

    #[test]
    fn rules() {
        assert_eq!(events("idle", "printing"), [Event::Start]);
        assert_eq!(events("", "printing"), [Event::Start]); // app opened mid-job: turn the extraction on
        assert_eq!(events("paused", "printing"), []);
        assert_eq!(events("printing", "done"), [Event::End]);
        assert_eq!(events("printing", "alarm"), [Event::End, Event::Alarm]);
        assert_eq!(events("idle", "alarm"), []); // GRBL power-up alarm
        assert!(!still(Event::End, "printing"));

        let p = |kind, host: &str| Plug { event: Event::Start, kind, host: host.into(), on: true, delay: 0 };
        assert_eq!(url(&p(PlugKind::Shelly, "10.0.0.5")).unwrap(), "http://10.0.0.5/rpc/Switch.Set?id=0&on=true");
        assert_eq!(url(&p(PlugKind::Tasmota, "plug.local")).unwrap(), "http://plug.local/cm?cmnd=Power%20On");
        assert!(url(&p(PlugKind::Shelly1, "10.0.0.5/x")).is_err());
        assert!(url(&p(PlugKind::Url, "10.0.0.5")).is_err());
        assert!(url(&p(PlugKind::Kasa, "10.0.0.5")).is_err());
        assert!(kasa_addr(&p(PlugKind::Kasa, "10.0.0.5:9999")).is_err());
        assert_eq!(kasa_addr(&p(PlugKind::Kasa, " 10.0.0.5 ")).unwrap(), "10.0.0.5:9999");
        assert_eq!(url(&p(PlugKind::Tasmota, "10.0.0.5:8080")).unwrap(), "http://10.0.0.5:8080/cm?cmnd=Power%20On"); // ports still fine there

        // Kasa: 4-byte length, then each byte XORed with the previous scrambled byte, starting from 171.
        let on = kasa_request(true);
        let body = br#"{"system":{"set_relay_state":{"state":1}}}"#;
        assert_eq!(on[..4], (body.len() as u32).to_be_bytes());
        assert_eq!(on[4], 171 ^ b'{');
        assert_eq!(on[5], on[4] ^ b'"');
        assert_eq!(kasa_xor(&on[4..], false), body);
        assert!(kasa_xor(&kasa_request(false)[4..], false).ends_with(br#""state":0}}}"#));
        let reply = |json: &str| kasa_xor(json.as_bytes(), true);
        assert_eq!(kasa_reply(&reply(r#"{"system":{"set_relay_state":{"err_code":0}}}"#)).unwrap(), r#"{"system":{"set_relay_state":{"err_code":0}}}"#);
        assert!(kasa_reply(&reply(r#"{"system":{"set_relay_state":{"err_code":-1}}}"#)).is_err());
        assert!(kasa_reply(&reply(r#"{"system":{}}"#)).is_err());
        assert!(kasa_reply(b"not json").is_err());
        let shop = |pl: Plug| Shop { plugs: vec![pl], ..Default::default() };
        assert!(validate(&shop(p(PlugKind::Kasa, "10.0.0.5"))).is_ok()); // saved without a URL
        assert!(validate(&shop(p(PlugKind::Kasa, "10.0.0.5:9999"))).is_err());
        assert!(validate(&shop(p(PlugKind::Wiz, "10.0.0.6"))).is_ok());

        assert!(url(&p(PlugKind::Wiz, "10.0.0.6")).is_err());
        assert_eq!(wiz_addr(&p(PlugKind::Wiz, "10.0.0.6")).unwrap(), "10.0.0.6:38899");
        assert!(wiz_addr(&p(PlugKind::Wiz, "10.0.0.6:38899")).is_err());
        assert_eq!(wiz_request(true), r#"{"method":"setState","params":{"state":true}}"#);
        assert_eq!(wiz_request(false), r#"{"method":"setState","params":{"state":false}}"#);
        assert_eq!(wiz_reply(br#"{"method":"setState","env":"pro","result":{"success":true}}"#).unwrap(), r#"{"env":"pro","method":"setState","result":{"success":true}}"#);
        assert!(wiz_reply(br#"{"method":"setState","env":"pro","error":{"code":-32600,"message":"Invalid Request"}}"#).is_err());
        assert!(wiz_reply(br#"{"method":"setState","result":{}}"#).is_err());
        assert!(wiz_reply(b"not json").is_err());

        // The test button shows an HTTP plug's status and a short, one-line body.
        assert_eq!(http_answer("200 OK", ""), "HTTP 200 OK");
        assert_eq!(http_answer("200 OK", "{\"was_on\":false}\n"), r#"HTTP 200 OK · {"was_on":false}"#);
        assert_eq!(http_answer("404 Not Found", "<html>\n  <b>no</b>\n</html>"), "HTTP 404 Not Found · <html> <b>no</b> </html>");
        let long = http_answer("200 OK", &"é".repeat(300));
        assert!(long.ends_with('…') && long.chars().count() == "HTTP 200 OK · ".chars().count() + 201);

        let mut s = Shop { tasks: vec![Task { name: "lube".into(), every: 10.0, last: 0.0 }], ..Default::default() };
        assert!(tick(&mut s, 9.9).is_empty());
        assert_eq!(tick(&mut s, 0.2), ["lube"]);
        assert!(tick(&mut s, 1.0).is_empty()); // only once

        let j = Job { device: "1".into(), name: "P1S".into(), file: "a, \"b\".gcode".into(), start: 1, end: 61, run_s: 60, result: "done".into(), partial: false, project: None };
        assert_eq!(csv(&[j]).lines().nth(1).unwrap(), "P1S,\"a, \"\"b\"\".gcode\",1,61,1.0,done,false");
    }

    fn st(online: bool, state: &str, file: &str) -> Status {
        Status { id: "1".into(), name: "P1S".into(), online, state: state.into(), file: Some(file.into()).filter(|f: &String| !f.is_empty()), ..Default::default() }
    }

    #[test]
    fn job_tracking() {
        let mut open = None;
        // watched start → run → finish
        assert!(track(&mut open, &st(true, "idle", ""), &st(true, "printing", "a"), 0.0, 100).1);
        assert!(track(&mut open, &st(true, "printing", "a"), &st(true, "printing", "a"), 3.0, 103).0.is_none());
        let j = track(&mut open, &st(true, "printing", "a"), &st(true, "done", "a"), 3.0, 106).0.unwrap();
        assert_eq!((j.result.as_str(), j.start, j.end, j.run_s, j.partial), ("done", 100, 106, 3, false));
        assert!(open.is_none());

        // stopped by hand while watched: keeps the machine's state (idle = "stopped")
        track(&mut open, &st(true, "idle", ""), &st(true, "printing", "a"), 0.0, 0);
        assert_eq!(track(&mut open, &st(true, "printing", "a"), &st(true, "idle", ""), 0.0, 10).0.unwrap().result, "idle");

        // power cut: MakerMon restarts (prev = nothing seen yet) and the printer is idle → interrupted at last sighting
        track(&mut open, &st(true, "idle", ""), &st(true, "printing", "a"), 0.0, 0);
        track(&mut open, &st(true, "printing", "a"), &st(true, "printing", "a"), 60.0, 60);
        let j = track(&mut open, &Status::default(), &st(true, "idle", ""), 0.0, 5000).0.unwrap();
        assert_eq!((j.result.as_str(), j.end, j.run_s), ("interrupted", 60, 60));

        // machine blinks off and comes back idle while MakerMon kept running → interrupted too
        track(&mut open, &st(true, "idle", ""), &st(true, "printing", "a"), 0.0, 0);
        assert!(track(&mut open, &st(true, "printing", "a"), &st(false, "printing", "a"), 0.0, 30).0.is_none());
        assert_eq!(track(&mut open, &st(false, "printing", "a"), &st(true, "idle", ""), 0.0, 400).0.unwrap().result, "interrupted");

        // finished while unseen (same file): keeps its real result
        track(&mut open, &st(true, "idle", ""), &st(true, "printing", "a"), 0.0, 0);
        assert_eq!(track(&mut open, &Status::default(), &st(true, "done", "a"), 0.0, 9000).0.unwrap().result, "done");

        // MakerMon restarts mid-job: same job carries on, marked partial (the gap wasn't counted)
        track(&mut open, &st(true, "idle", ""), &st(true, "printing", "a"), 0.0, 0);
        assert!(!track(&mut open, &Status::default(), &st(true, "printing", "a"), 0.0, 600).1);
        assert!(open.as_ref().unwrap().job.partial && open.as_ref().unwrap().job.start == 0);

        // came back running a different file: old one interrupted, new one starts (partial: start unseen)
        let (gone, started) = track(&mut open, &Status::default(), &st(true, "printing", "b"), 0.0, 700);
        assert_eq!((gone.unwrap().result.as_str(), started), ("interrupted", true));
        assert!(open.as_ref().unwrap().job.partial);

        // offline for over a day: closed as interrupted
        assert!(track(&mut open, &st(true, "printing", "b"), &st(false, "printing", "b"), 0.0, 700 + STALE_S).0.is_none());
        assert_eq!(track(&mut open, &st(false, "printing", "b"), &st(false, "printing", "b"), 0.0, 701 + STALE_S).0.unwrap().result, "interrupted");
        assert!(open.is_none());
    }
}
