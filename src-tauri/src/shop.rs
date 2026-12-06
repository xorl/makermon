//! Per-device workshop extras, saved in shop.json: run hours with maintenance reminders, macro buttons,
//! and smart-plug rules (dust collector on when a job starts, power off on an alarm, …).

use serde::{Deserialize, Serialize};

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

// ponytail: relay/switch 0 only; other channels or brands go through the Url kind.
pub fn url(p: &Plug) -> Result<String, String> {
    let h = p.host.trim();
    if matches!(p.kind, PlugKind::Url) {
        return if h.starts_with("http://") || h.starts_with("https://") { Ok(h.into()) } else { Err("plug URL must start with http://".into()) };
    }
    if h.is_empty() || h.contains(['/', '?', '#', ' ', '@']) {
        return Err("plug host: just the IP or hostname, e.g. 192.168.1.40".into());
    }
    Ok(match p.kind {
        PlugKind::Shelly => format!("http://{h}/rpc/Switch.Set?id=0&on={}", p.on),
        PlugKind::Shelly1 => format!("http://{h}/relay/0?turn={}", if p.on { "on" } else { "off" }),
        PlugKind::Tasmota => format!("http://{h}/cm?cmnd=Power%20{}", if p.on { "On" } else { "Off" }),
        PlugKind::Url => unreachable!(),
    })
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
    s.plugs.iter().try_for_each(|p| url(p).map(drop))
}

#[cfg(test)]
mod tests {
    use super::*;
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

        let mut s = Shop { tasks: vec![Task { name: "lube".into(), every: 10.0, last: 0.0 }], ..Default::default() };
        assert!(tick(&mut s, 9.9).is_empty());
        assert_eq!(tick(&mut s, 0.2), ["lube"]);
        assert!(tick(&mut s, 1.0).is_empty()); // only once
    }
}
