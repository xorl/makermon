//! Error codes -> human text.
//! Bambu: Bambu Lab's public code list (same source Bambu Studio uses), fetched at startup and cached on disk
//! so it keeps working on a LAN-only network after the first run. GRBL: the v1.1 code tables, embedded.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, RwLock},
    time::Duration,
};

use serde_json::Value;

const BAMBU_URL: &str = "https://e.bambulab.com/query.php?lang=en";
static BAMBU: LazyLock<RwLock<HashMap<String, String>>> = LazyLock::new(Default::default);

// ponytail: loaded once per launch; schedule a refresh if long-running sessions miss new firmware codes.
pub async fn load_bambu(http: reqwest::Client, cache: PathBuf) {
    let fetched = async { http.get(BAMBU_URL).timeout(Duration::from_secs(20)).send().await?.error_for_status()?.text().await }.await;
    let table = match fetched.ok().and_then(|t| parse_bambu(&t).map(|m| (t, m))) {
        Some((text, m)) => {
            let _ = std::fs::create_dir_all(cache.parent().unwrap()).and_then(|_| std::fs::write(&cache, text));
            Some(m)
        }
        None => std::fs::read_to_string(&cache).ok().and_then(|t| parse_bambu(&t)),
    };
    match table {
        Some(m) => *BAMBU.write().unwrap() = m,
        None => eprintln!("Bambu error list unavailable (offline, no cache): showing raw codes"),
    }
}

fn parse_bambu(text: &str) -> Option<HashMap<String, String>> {
    let v: Value = serde_json::from_str(text).ok()?;
    let mut m = HashMap::new();
    for kind in ["device_error", "device_hms"] {
        for e in v["data"][kind]["en"].as_array()? {
            if let (Some(code), Some(intro)) = (e["ecode"].as_str(), e["intro"].as_str()) {
                if !intro.is_empty() {
                    m.insert(code.to_uppercase(), intro.to_string());
                }
            }
        }
    }
    (!m.is_empty()).then_some(m)
}

/// "07008003" -> "0700_8003", the way Bambu Studio and the wiki print codes.
fn grouped(hex: &str) -> String {
    hex.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("_")
}

fn bambu_lookup(key: String, prefix: &str) -> String {
    match BAMBU.read().unwrap().get(&key) {
        Some(text) => format!("{text} [{prefix}{}]", grouped(&key)),
        None => format!("{prefix}{} (unknown code)", grouped(&key)),
    }
}

/// `print_error` from the report, e.g. 0x7008003.
pub fn bambu_error(code: u64) -> String {
    bambu_lookup(format!("{code:08X}"), "")
}

/// One entry of the report's `hms` array.
pub fn bambu_hms(attr: u64, code: u64) -> String {
    bambu_lookup(format!("{attr:08X}{code:08X}"), "HMS_")
}

/// A GRBL `ALARM:n` or `error:n` line -> "ALARM:1 Hard limit — Hard limit has been triggered…".
pub fn grbl(line: &str) -> String {
    let (table, n) = match line.split_once(':') {
        Some(("ALARM", n)) => (GRBL_ALARMS, n),
        Some(("error", n)) => (GRBL_ERRORS, n),
        _ => return line.into(),
    };
    let found = n.trim().parse::<u32>().ok().and_then(|n| table.iter().find(|(c, ..)| *c == n));
    match found {
        Some((_, msg, desc)) => format!("{line} {msg}: {desc}"),
        None => line.into(),
    }
}

// GRBL v1.1 alarm and error codes. Numbers and short names follow the protocol; the explanations are our own
// wording (written for MakerMon, not copied from GRBL's GPL documentation).
const GRBL_ALARMS: &[(u32, &str, &str)] = &[
    (1, "Hard limit", "A limit switch tripped while moving. The machine stopped abruptly, so its position is probably lost: home it again."),
    (2, "Soft limit", "The job asked for a move beyond the machine's travel. The position is still known, so unlocking is safe."),
    (3, "Abort during cycle", "Reset while moving. The sudden stop probably lost the position: home it again."),
    (4, "Probe fail", "The probe was already in the wrong state (touching or not) before the probe move started."),
    (5, "Probe fail", "The probe never made contact within the programmed distance (G38.2 / G38.4)."),
    (6, "Homing fail", "Homing was interrupted by a reset."),
    (7, "Homing fail", "The safety door opened during homing."),
    (8, "Homing fail", "Backing off didn't release the limit switch. Raise the pull-off distance or check the switch wiring."),
    (9, "Homing fail", "No limit switch was found within the search distance. Check max travel, the pull-off distance and the wiring."),
    (10, "Homing fail", "On a dual-motor axis, the second switch didn't trip soon enough after the first. Check the wiring or the allowed difference."),
];
const GRBL_ERRORS: &[(u32, &str, &str)] = &[
    (1, "Expected command letter", "A G-code word needs a letter before its number, and none was found."),
    (2, "Bad number format", "A number is missing or isn't written correctly."),
    (3, "Invalid statement", "Unknown '$' command."),
    (4, "Value < 0", "A value that must be positive was negative."),
    (5, "Setting disabled", "Homing was requested but isn't turned on in the settings."),
    (6, "Value < 3 usec", "The step pulse time must be over 3 microseconds."),
    (7, "EEPROM read fail. Using defaults", "Settings couldn't be read from memory and were reset to defaults: check them."),
    (8, "Not idle", "This '$' command only works while the machine is idle."),
    (9, "G-code lock", "G-code is refused while in alarm or jogging."),
    (10, "Homing not enabled", "Soft limits need homing turned on."),
    (11, "Line overflow", "The line was too long and wasn't run."),
    (12, "Step rate > 30kHz", "That setting would need more steps per second than the controller can produce."),
    (13, "Check Door", "The safety door is open."),
    (14, "Line length exceeded", "The startup or build-info line is too long to store."),
    (15, "Travel exceeded", "The jog would go past the machine's travel, so it was ignored."),
    (16, "Invalid jog command", "The jog command is missing '=' or contains G-code that isn't allowed in a jog."),
    (17, "Setting disabled", "Laser mode needs a PWM spindle output."),
    (20, "Unsupported command", "The line contains a G-code command that isn't supported."),
    (21, "Modal group violation", "The line has two commands that can't be combined (same modal group)."),
    (22, "Undefined feed rate", "No feed rate has been set yet."),
    (23, "Invalid gcode ID:23", "This command needs a whole-number value."),
    (24, "Invalid gcode ID:24", "Two commands on the line both want the axis words."),
    (25, "Invalid gcode ID:25", "A G-code word appears twice on the line."),
    (26, "Invalid gcode ID:26", "The command needs axis words and the line has none."),
    (27, "Invalid gcode ID:27", "The line number isn't valid."),
    (28, "Invalid gcode ID:28", "The command is missing a value it needs."),
    (29, "Invalid gcode ID:29", "G59.1, G59.2 and G59.3 coordinate systems aren't supported."),
    (30, "Invalid gcode ID:30", "G53 only works with G0 and G1."),
    (31, "Invalid gcode ID:31", "The line has axis words that nothing uses."),
    (32, "Invalid gcode ID:32", "A G2/G3 arc needs at least one axis word in the arc's plane."),
    (33, "Invalid gcode ID:33", "The move's target isn't valid."),
    (34, "Invalid gcode ID:34", "The arc radius isn't valid."),
    (35, "Invalid gcode ID:35", "A G2/G3 arc needs at least one offset word (I, J, K) in the arc's plane."),
    (36, "Invalid gcode ID:36", "The line has values that nothing uses."),
    (37, "Invalid gcode ID:37", "The G43.1 tool length offset isn't on the configured tool length axis."),
    (38, "Invalid gcode ID:38", "The tool number is higher than supported."),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups() {
        let sample = r#"{"data":{"device_error":{"en":[{"ecode":"07008003","intro":"Failed to pull out the filament."}]},
                                  "device_hms":{"en":[{"ecode":"0300180000010006","intro":"Leveling data abnormal."},{"ecode":"0500020000030012","intro":""}]}}}"#;
        *BAMBU.write().unwrap() = parse_bambu(sample).unwrap();
        assert_eq!(bambu_error(0x7008003), "Failed to pull out the filament. [0700_8003]");
        assert_eq!(bambu_hms(0x0300_1800, 0x0001_0006), "Leveling data abnormal. [HMS_0300_1800_0001_0006]");
        assert_eq!(bambu_error(0x0500_4001), "0500_4001 (unknown code)");
        assert!(grbl("ALARM:1").starts_with("ALARM:1 Hard limit: A limit switch tripped"));
        assert!(grbl("error:20").starts_with("error:20 Unsupported command"));
        assert_eq!(grbl("error:999"), "error:999");
    }
}
