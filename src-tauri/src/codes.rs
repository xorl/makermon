//! Error codes -> human text.
//! Bambu: Bambu Lab's public code list (same source Bambu Studio uses), fetched at startup and cached on disk
//! so it keeps working on a LAN-only network after the first run. GRBL: the official v1.1 tables, embedded.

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

// Generated from gnea/grbl doc/csv/{alarm,error}_codes_en_US.csv (GRBL v1.1).
const GRBL_ALARMS: &[(u32, &str, &str)] = &[
    (1, "Hard limit", "Hard limit has been triggered. Machine position is likely lost due to sudden halt. Re-homing is highly recommended."),
    (2, "Soft limit", "Soft limit alarm. G-code motion target exceeds machine travel. Machine position retained. Alarm may be safely unlocked."),
    (3, "Abort during cycle", "Reset while in motion. Machine position is likely lost due to sudden halt. Re-homing is highly recommended."),
    (4, "Probe fail", "Probe fail. Probe is not in the expected initial state before starting probe cycle when G38.2 and G38.3 is not triggered and G38.4 and G38.5 is triggered."),
    (5, "Probe fail", "Probe fail. Probe did not contact the workpiece within the programmed travel for G38.2 and G38.4."),
    (6, "Homing fail", "Homing fail. The active homing cycle was reset."),
    (7, "Homing fail", "Homing fail. Safety door was opened during homing cycle."),
    (8, "Homing fail", "Homing fail. Pull off travel failed to clear limit switch. Try increasing pull-off setting or check wiring."),
    (9, "Homing fail", "Homing fail. Could not find limit switch within search distances. Try increasing max travel, decreasing pull-off distance, or check wiring."),
    (10, "Homing fail", "Homing fail. Second dual axis limit switch failed to trigger within configured search distance after first. Try increasing trigger fail distance or check wiring."),
];
const GRBL_ERRORS: &[(u32, &str, &str)] = &[
    (1, "Expected command letter", "G-code words consist of a letter and a value. Letter was not found."),
    (2, "Bad number format", "Missing the expected G-code word value or numeric value format is not valid."),
    (3, "Invalid statement", "Grbl '$' system command was not recognized or supported."),
    (4, "Value < 0", "Negative value received for an expected positive value."),
    (5, "Setting disabled", "Homing cycle failure. Homing is not enabled via settings."),
    (6, "Value < 3 usec", "Minimum step pulse time must be greater than 3usec."),
    (7, "EEPROM read fail. Using defaults", "An EEPROM read failed. Auto-restoring affected EEPROM to default values."),
    (8, "Not idle", "Grbl '$' command cannot be used unless Grbl is IDLE. Ensures smooth operation during a job."),
    (9, "G-code lock", "G-code commands are locked out during alarm or jog state."),
    (10, "Homing not enabled", "Soft limits cannot be enabled without homing also enabled."),
    (11, "Line overflow", "Max characters per line exceeded. Received command line was not executed."),
    (12, "Step rate > 30kHz", "Grbl '$' setting value cause the step rate to exceed the maximum supported."),
    (13, "Check Door", "Safety door detected as opened and door state initiated."),
    (14, "Line length exceeded", "Build info or startup line exceeded EEPROM line length limit. Line not stored."),
    (15, "Travel exceeded", "Jog target exceeds machine travel. Jog command has been ignored."),
    (16, "Invalid jog command", "Jog command has no '=' or contains prohibited g-code."),
    (17, "Setting disabled", "Laser mode requires PWM output."),
    (20, "Unsupported command", "Unsupported or invalid g-code command found in block."),
    (21, "Modal group violation", "More than one g-code command from same modal group found in block."),
    (22, "Undefined feed rate", "Feed rate has not yet been set or is undefined."),
    (23, "Invalid gcode ID:23", "G-code command in block requires an integer value."),
    (24, "Invalid gcode ID:24", "More than one g-code command that requires axis words found in block."),
    (25, "Invalid gcode ID:25", "Repeated g-code word found in block."),
    (26, "Invalid gcode ID:26", "No axis words found in block for g-code command or current modal state which requires them."),
    (27, "Invalid gcode ID:27", "Line number value is invalid."),
    (28, "Invalid gcode ID:28", "G-code command is missing a required value word."),
    (29, "Invalid gcode ID:29", "G59.x work coordinate systems are not supported."),
    (30, "Invalid gcode ID:30", "G53 only allowed with G0 and G1 motion modes."),
    (31, "Invalid gcode ID:31", "Axis words found in block when no command or current modal state uses them."),
    (32, "Invalid gcode ID:32", "G2 and G3 arcs require at least one in-plane axis word."),
    (33, "Invalid gcode ID:33", "Motion command target is invalid."),
    (34, "Invalid gcode ID:34", "Arc radius value is invalid."),
    (35, "Invalid gcode ID:35", "G2 and G3 arcs require at least one in-plane offset word."),
    (36, "Invalid gcode ID:36", "Unused value words found in block."),
    (37, "Invalid gcode ID:37", "G43.1 dynamic tool length offset is not assigned to configured tool length axis."),
    (38, "Invalid gcode ID:38", "Tool number greater than max supported value."),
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
        assert!(grbl("ALARM:1").starts_with("ALARM:1 Hard limit: Hard limit has been triggered"));
        assert!(grbl("error:20").starts_with("error:20 Unsupported command"));
        assert_eq!(grbl("error:999"), "error:999");
    }
}
