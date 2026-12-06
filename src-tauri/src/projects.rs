//! Projects (projects.json): lists of files to print, with how many of each. Finished jobs are matched to a
//! project by file name, with no prompt, so the user only watches the counts go up. A project can also send
//! every job and its progress to a Google Sheet through an Apps Script web app that the user deploys from
//! their own sheet (MakerMon never signs in to Google).

use serde::{Deserialize, Serialize};

use crate::shop::Job;

#[derive(Serialize, Deserialize, Clone)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// Unix seconds. Older projects are filled first when two want the same file.
    pub created: u64,
    /// Archived projects keep their counts but stop taking jobs.
    #[serde(default = "yes")]
    pub active: bool,
    #[serde(default)]
    pub parts: Vec<Part>,
    /// Apps Script web app URL (…/exec). Its secret is in the credential store under `sheet:{id}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
}
fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Part {
    /// As the user wrote it; matched through `key`.
    pub file: String,
    /// Parts wanted.
    pub qty: u32,
    /// Parts each finished job makes (a full plate).
    #[serde(default = "one")]
    pub per: u32,
    /// Parts made so far. Counted by MakerMon, and editable for parts made before or without it.
    #[serde(default)]
    pub done: u32,
}
fn one() -> u32 {
    1
}

/// Suffixes slicers and machines add; removed (repeatedly) to compare file names.
const EXTS: &[&str] = &[".3mf", ".gcode", ".bgcode", ".gco", ".g", ".nc", ".ngc", ".tap", ".cnc", ".stl", ".step"];

/// Match key: file name without folders, extensions or case. "Parts/Bracket-V2.gcode.3mf" → "bracket-v2".
pub fn key(file: &str) -> String {
    let mut k = file.rsplit(['/', '\\']).next().unwrap_or("").trim().to_lowercase();
    while let Some(e) = EXTS.iter().find(|e| k.len() > e.len() && k.ends_with(*e)) {
        k.truncate(k.len() - e.len());
    }
    k
}

/// How well a part's key fits a job's key: 2 = same name, 1 = the slicer added "_PLA_1h20m"-style details
/// after it (Orca/Prusa default naming), 0 = no match.
fn fit(part: &str, job: &str) -> u8 {
    if part.is_empty() {
        0
    } else if part == job {
        2
    } else if job.strip_prefix(part).is_some_and(|rest| rest.starts_with('_')) {
        1
    } else {
        0
    }
}

/// Finds the project and part a finished job belongs to: the best-fitting name among active projects; among
/// equally good fits, the oldest project that still needs the part, else the oldest one.
pub fn assign(projects: &[Project], file: &str) -> Option<(usize, usize)> {
    let k = key(file);
    let mut hits: Vec<(u8, bool, u64, usize, usize)> = vec![];
    for (pi, p) in projects.iter().enumerate().filter(|(_, p)| p.active) {
        for (i, part) in p.parts.iter().enumerate() {
            let f = fit(&key(&part.file), &k);
            if f > 0 {
                hits.push((f, part.done < part.qty, p.created, pi, i));
            }
        }
    }
    // Best fit, then still needed, then oldest.
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    hits.first().map(|h| (h.3, h.4))
}

/// Records a job against its project. Returns the project's index, and whether this job completed it.
pub fn record(projects: &mut [Project], job: &mut Job) -> Option<(usize, bool)> {
    let (pi, i) = assign(projects, &job.file)?;
    let p = &mut projects[pi];
    job.project = Some(p.id.clone());
    if job.result != "done" {
        return Some((pi, false));
    }
    let was = complete(p);
    let part = &mut p.parts[i];
    part.done = part.done.saturating_add(part.per.max(1));
    Some((pi, !was && complete(p)))
}

pub fn complete(p: &Project) -> bool {
    !p.parts.is_empty() && p.parts.iter().all(|x| x.done >= x.qty)
}

/// Reads a list pasted from a spreadsheet or typed: one file per line, then optional qty, parts per job and
/// done, separated by tabs (a spreadsheet paste) or commas. A first row whose qty isn't a number is a header.
pub fn parse(text: &str) -> Result<Vec<Part>, String> {
    let mut out: Vec<Part> = vec![];
    for (n, line) in text.lines().enumerate() {
        let cols: Vec<&str> = if line.contains('\t') { line.split('\t') } else { line.split(',') }.map(str::trim).collect();
        let file = cols[0];
        if file.is_empty() {
            continue;
        }
        let num = |i: usize, default: u32| -> Result<u32, ()> {
            match cols.get(i).copied().filter(|c| !c.is_empty()) {
                None => Ok(default),
                Some(c) => c.parse().map_err(drop),
            }
        };
        let (Ok(qty), Ok(per), Ok(done)) = (num(1, 1), num(2, 1), num(3, 0)) else {
            if n == 0 && out.is_empty() {
                continue; // header row
            }
            return Err(format!("line {}: after the file name come numbers: qty, parts per job, done", n + 1));
        };
        if qty == 0 || per == 0 {
            return Err(format!("line {}: qty and parts per job start at 1", n + 1));
        }
        match out.iter_mut().find(|p| key(&p.file) == key(file)) {
            Some(p) => {
                p.qty += qty; // the same file listed twice (e.g. two orders): one row with both quantities
                p.done += done;
            }
            None => out.push(Part { file: file.to_string(), qty, per, done }),
        }
    }
    Ok(out)
}

pub fn validate(p: &Project) -> Result<(), String> {
    if p.name.trim().is_empty() {
        return Err("give the project a name".into());
    }
    if p.parts.iter().any(|x| key(&x.file).is_empty() || x.qty == 0 || x.per == 0) {
        return Err("each file needs a name, a qty and parts per job of at least 1".into());
    }
    Ok(())
}

/// An Apps Script web app URL, as Deploy shows it (personal or Workspace account).
pub fn check_url(url: &str) -> Result<(), String> {
    let ok = (url.starts_with("https://script.google.com/macros/s/") || url.starts_with("https://script.google.com/a/macros/"))
        && url.ends_with("/exec");
    if ok { Ok(()) } else { Err("paste the web app URL from Deploy: https://script.google.com/macros/s/…/exec".into()) }
}

// ---------- Google Sheets ----------

/// One row (or just a progress refresh, when `job` is None) waiting to go to a project's sheet.
#[derive(Serialize, Deserialize, Clone)]
pub struct Outgoing {
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Job>,
}

/// What the script receives.
pub fn payload(secret: &str, p: Option<&Project>, job: Option<&Job>) -> serde_json::Value {
    use serde_json::json;
    let mut v = json!({ "secret": secret });
    if let Some(p) = p {
        v["project"] = json!({ "id": p.id, "name": p.name });
        v["progress"] = p.parts.iter().map(|x| json!({ "file": x.file, "qty": x.qty, "per": x.per, "done": x.done, "remaining": x.qty.saturating_sub(x.done) })).collect();
    }
    if let Some(j) = job {
        v["job"] = json!({
            "id": format!("{}-{}", j.device, j.start), "end": j.end, "machine": j.name, "file": j.file,
            "key": key(&j.file), "run_min": (j.run_s as f64 / 6.0).round() / 10.0, "result": j.result,
        });
    }
    v
}

/// The script the user pastes into their sheet (Extensions → Apps Script).
pub fn script(secret: &str) -> String {
    SCRIPT.replace("{{SECRET}}", secret)
}

const SCRIPT: &str = r#"// MakerMon → this Google Sheet.
// 1. Paste this over everything in Extensions → Apps Script, and save.
// 2. Deploy → New deployment → type "Web app". Execute as: Me. Who has access: Anyone.
// 3. Allow access when Google asks ("Google hasn't verified this app": it's your own script,
//    so Advanced → Go to …). Copy the web app URL into MakerMon.
// MakerMon adds a row to "MakerMon history" for each job of the project, and keeps
// "MakerMon progress" up to date. Only requests carrying this secret are accepted.
const SECRET = '{{SECRET}}';

function doPost(e) {
  let req;
  try { req = JSON.parse(e.postData.contents); } catch (err) { return reply({ ok: false, error: 'not a MakerMon request' }); }
  if (req.secret !== SECRET) return reply({ ok: false, error: 'wrong secret: copy the script from MakerMon again and redeploy' });
  const lock = LockService.getScriptLock();
  lock.waitLock(30000);
  try {
    const ss = SpreadsheetApp.getActiveSpreadsheet();
    const hist = sheet(ss, 'MakerMon history', ['Ended', 'Project', 'Machine', 'File', 'Match key', 'Run (min)', 'Result', 'Job ID']);
    if (req.job) {
      const j = req.job;
      const seen = hist.getRange('H:H').createTextFinder(j.id).matchEntireCell(true).findNext();
      if (!seen) hist.appendRow([new Date(j.end * 1000), req.project.name, j.machine, j.file, j.key, j.run_min, j.result, j.id].map(cell));
    }
    if (req.progress) {
      const prog = sheet(ss, 'MakerMon progress', ['Project', 'File', 'Qty', 'Per job', 'Done', 'Remaining', 'Project ID']);
      const rows = prog.getDataRange().getValues().slice(1).filter((r) => r[6] !== req.project.id);
      req.progress.forEach((x) => rows.push([req.project.name, x.file, x.qty, x.per, x.done, x.remaining, req.project.id].map(cell)));
      prog.getRange(2, 1, Math.max(prog.getLastRow() - 1, 1), 7).clearContent();
      if (rows.length) prog.getRange(2, 1, rows.length, 7).setValues(rows);
    }
    return reply({ ok: true, sheet: ss.getName() });
  } finally {
    lock.releaseLock();
  }
}

function sheet(ss, name, header) {
  let s = ss.getSheetByName(name);
  if (!s) {
    s = ss.insertSheet(name);
    s.appendRow(header);
    s.setFrozenRows(1);
    s.getRange(1, 1, 1, header.length).setFontWeight('bold');
  }
  return s;
}

// A file name starting with = + - @ would run as a formula.
function cell(v) {
  return typeof v === 'string' && /^[=+\-@]/.test(v) ? "'" + v : v;
}

function reply(o) {
  return ContentService.createTextOutput(JSON.stringify(o)).setMimeType(ContentService.MimeType.JSON);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn proj(id: &str, created: u64, parts: &[(&str, u32, u32, u32)]) -> Project {
        let parts = parts.iter().map(|&(f, qty, per, done)| Part { file: f.into(), qty, per, done }).collect();
        Project { id: id.into(), name: id.into(), created, active: true, parts, sheet: None }
    }
    fn job(file: &str, result: &str) -> Job {
        Job { device: "1".into(), name: "P1S".into(), file: file.into(), start: 1, end: 2, run_s: 1, result: result.into(), partial: false, project: None }
    }

    #[test]
    fn keys() {
        assert_eq!(key("Parts/Bracket-V2.gcode.3mf"), "bracket-v2");
        assert_eq!(key(r"C:\jobs\Lid.NC"), "lid");
        assert_eq!(key("plate.gcode"), "plate");
        assert_eq!(key(".gcode"), ".gcode"); // never down to nothing
        assert_eq!(fit("bracket", "bracket_pla_1h20m"), 1);
        assert_eq!(fit("bracket", "bracket-v2"), 0);
    }

    #[test]
    fn assigns_in_order() {
        let mut ps = vec![proj("new", 20, &[("Bracket", 2, 1, 0)]), proj("old", 10, &[("bracket.3mf", 4, 2, 0)])];
        // oldest project that still needs it, a plate of 2 per job
        let mut j = job("bracket.gcode.3mf", "done");
        assert_eq!(record(&mut ps, &mut j), Some((1, false)));
        assert_eq!(j.project.as_deref(), Some("old"));
        assert_eq!(record(&mut ps, &mut job("bracket", "done")), Some((1, true))); // 4/4: complete
        assert_eq!(record(&mut ps, &mut job("Bracket_PLA_1h", "done")), Some((0, false))); // then the next project
        // a failed job is tagged with the project but counts nothing
        let mut f = job("bracket", "failed");
        assert_eq!(record(&mut ps, &mut f), Some((0, false)));
        assert_eq!((f.project.as_deref(), ps[0].parts[0].done), (Some("new"), 1));
        // all full: the oldest gets the extra
        record(&mut ps, &mut job("bracket", "done"));
        assert_eq!(record(&mut ps, &mut job("bracket", "done")).unwrap().0, 1);
        // exact name beats the slicer-suffixed one; archived and unknown files take nothing
        let ps2 = vec![proj("a", 1, &[("lid", 1, 1, 0)]), proj("b", 2, &[("lid_pla", 1, 1, 1)])];
        assert_eq!(assign(&ps2, "lid_pla.gcode"), Some((1, 0)));
        assert_eq!(assign(&ps2, "base.gcode"), None);
        let mut ps3 = ps2.clone();
        ps3[1].active = false;
        assert_eq!(assign(&ps3, "lid_pla.gcode"), Some((0, 0)));
    }

    #[test]
    fn parses_lists() {
        let tsv = "File\tQty\tPer plate\nBracket\t10\t4\nLid\t2\nBracket\t2\t4\t1\n\n";
        assert_eq!(parse(tsv).unwrap(), vec![Part { file: "Bracket".into(), qty: 12, per: 4, done: 1 }, Part { file: "Lid".into(), qty: 2, per: 1, done: 0 }]);
        assert_eq!(parse("knob, 3").unwrap()[0].qty, 3);
        assert_eq!(parse("knob").unwrap()[0].qty, 1);
        assert!(parse("knob, 3\nlid, many").is_err());
        assert!(parse("knob, 0").is_err());
    }

    #[test]
    fn urls_and_payload() {
        assert!(check_url("https://script.google.com/macros/s/AKfy/exec").is_ok());
        assert!(check_url("https://script.google.com/a/macros/shop.com/s/AKfy/exec").is_ok());
        assert!(check_url("https://script.google.com/macros/s/AKfy/dev").is_err());
        assert!(check_url("https://evil.example/macros/s/x/exec").is_err());
        let p = proj("p", 1, &[("lid", 3, 1, 1)]);
        let v = payload("s3", Some(&p), Some(&job("Lid.gcode", "done")));
        assert_eq!(v["job"]["key"], "lid");
        assert_eq!(v["job"]["id"], "1-1");
        assert_eq!(v["progress"][0]["remaining"], 2);
        assert!(script("abc").contains("const SECRET = 'abc';"));
    }
}
