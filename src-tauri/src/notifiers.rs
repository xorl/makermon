//! Push-notification services, after Uptime Kuma's notification providers: each kind describes its form
//! fields (the UI builds the form from them) and how to send. Users add as many as they like, each with its
//! own event switches. Secret fields (tokens, webhook URLs) go to the credential store, never settings.json.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Input {
    Text,
    /// Stored in the credential store; shown as a password box.
    Secret,
    /// Must be http(s)://
    Url,
    Select,
}

#[derive(Serialize, Clone)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub input: Input,
    pub required: bool,
    pub placeholder: &'static str,
    /// Used when left empty.
    pub default: &'static str,
    /// (value, label) for Select.
    pub options: &'static [(&'static str, &'static str)],
}

#[derive(Serialize, Clone)]
pub struct Kind {
    pub id: &'static str,
    pub label: &'static str,
    pub fields: Vec<Field>,
    /// Can carry a camera photo.
    pub photo: bool,
    /// One line on where to get the details.
    pub help: &'static str,
}

const fn f(key: &'static str, label: &'static str, input: Input, required: bool, placeholder: &'static str) -> Field {
    Field { key, label, input, required, placeholder, default: "", options: &[] }
}
const fn sel(key: &'static str, label: &'static str, default: &'static str, options: &'static [(&'static str, &'static str)]) -> Field {
    Field { key, label, input: Input::Select, required: false, placeholder: "", default, options }
}
use Input::{Secret, Text, Url};

pub fn kinds() -> Vec<Kind> {
    let k = |id, label, photo, help, fields| Kind { id, label, fields, photo, help };
    vec![
        k("discord", "Discord", true, "Channel settings → Integrations → Webhooks → New Webhook → Copy URL.", vec![
            f("webhook_url", "webhook URL", Secret, true, "https://discord.com/api/webhooks/…"),
        ]),
        k("ntfy", "ntfy", false, "Free push to phones: install the ntfy app and subscribe to the same topic. Pick a hard-to-guess topic on ntfy.sh.", vec![
            Field { default: "https://ntfy.sh", ..f("server", "server", Url, false, "https://ntfy.sh") },
            f("topic", "topic", Text, true, "makermon-x7k2q"),
            sel("priority", "priority", "4", &[("1", "min"), ("2", "low"), ("3", "default"), ("4", "high"), ("5", "max")]),
            f("token", "access token or user:password", Secret, false, "only for protected topics"),
        ]),
        k("telegram", "Telegram", true, "Make a bot with @BotFather for the token; message it, then find your chat ID with @userinfobot.", vec![
            f("bot_token", "bot token", Secret, true, "123456:ABC-DEF…"),
            f("chat_id", "chat ID", Text, true, "123456789 or -100… for a group"),
            Field { default: "https://api.telegram.org", ..f("server", "API server", Url, false, "https://api.telegram.org") },
        ]),
        k("pushover", "Pushover", true, "User key from pushover.net; create an application there for the API token.", vec![
            f("user_key", "user key", Secret, true, ""),
            f("app_token", "application API token", Secret, true, ""),
            f("device", "device", Text, false, "all devices"),
            sel("priority", "priority", "0", &[("-2", "lowest"), ("-1", "low"), ("0", "normal"), ("1", "high")]),
        ]),
        k("gotify", "Gotify", false, "Your Gotify server → Apps → create an application and copy its token.", vec![
            f("server", "server", Url, true, "https://gotify.example.com"),
            f("app_token", "application token", Secret, true, ""),
            Field { default: "8", ..f("priority", "priority (0-10)", Text, false, "8") },
        ]),
        k("slack", "Slack", false, "Slack app → Incoming Webhooks → Add New Webhook to Workspace.", vec![
            f("webhook_url", "webhook URL", Secret, true, "https://hooks.slack.com/services/…"),
        ]),
        k("teams", "Microsoft Teams", false, "In the channel: ••• → Workflows → \"Post to a channel when a webhook request is received\".", vec![
            f("webhook_url", "workflow webhook URL", Secret, true, "https://….logic.azure.com/…"),
        ]),
        k("google_chat", "Google Chat", false, "Space → Apps & integrations → Webhooks → Add webhook.", vec![
            f("webhook_url", "webhook URL", Secret, true, "https://chat.googleapis.com/v1/spaces/…"),
        ]),
        k("matrix", "Matrix", false, "Use a separate account for MakerMon: its access token is in Element under Settings → Help & About.", vec![
            f("homeserver", "homeserver", Url, true, "https://matrix.org"),
            f("room_id", "internal room ID", Text, true, "!abc123:matrix.org"),
            f("access_token", "access token", Secret, true, ""),
        ]),
        k("mattermost", "Mattermost", false, "Integrations → Incoming Webhooks → Add.", vec![
            f("webhook_url", "webhook URL", Secret, true, "https://mattermost.example.com/hooks/…"),
            f("channel", "channel override", Text, false, "town-square"),
            f("username", "username override", Text, false, "MakerMon"),
        ]),
        k("rocket_chat", "Rocket.Chat", false, "Administration → Integrations → New → Incoming.", vec![
            f("webhook_url", "webhook URL", Secret, true, "https://chat.example.com/hooks/…"),
            f("channel", "channel override", Text, false, "#printers"),
        ]),
        k("home_assistant", "Home Assistant", false, "Profile → Security → Long-lived access tokens. The service is the notify target, e.g. mobile_app_pixel_8.", vec![
            f("url", "Home Assistant URL", Url, true, "http://homeassistant.local:8123"),
            f("token", "long-lived access token", Secret, true, ""),
            f("service", "notify service", Text, true, "mobile_app_my_phone"),
        ]),
        k("pushbullet", "Pushbullet", false, "pushbullet.com → Settings → Account → Create Access Token.", vec![
            f("access_token", "access token", Secret, true, ""),
        ]),
        k("signal", "Signal", true, "Needs a signal-cli-rest-api server (github.com/bbernhard/signal-cli-rest-api) with a registered number.", vec![
            f("url", "send URL", Url, true, "http://localhost:8080/v2/send"),
            f("number", "sender number", Text, true, "+15551234567"),
            f("recipients", "recipients (comma separated)", Text, true, "+15557654321"),
        ]),
        k("bark", "Bark (iOS)", false, "The Bark app shows your push URL, with its device key.", vec![
            f("endpoint", "push URL", Secret, true, "https://api.day.app/yourkey"),
            f("sound", "sound", Text, false, "default"),
        ]),
        k("webhook", "Webhook (JSON)", false, "POSTs {title, body, event, source, time} as JSON to any URL: Node-RED, n8n, Home Assistant webhooks, your own script.", vec![
            f("url", "URL", Secret, true, "https://example.com/hook"),
            f("bearer", "bearer token", Secret, false, "sent as Authorization: Bearer …"),
        ]),
        k("apprise", "Apprise (100+ more)", false, "Needs Apprise installed (pip install apprise). Covers email, SMS and many more services: see github.com/caronc/apprise/wiki.", vec![
            f("urls", "Apprise URL(s), space separated", Secret, true, "mailto://user:pass@gmail.com"),
        ]),
    ]
}

/// Which alerts a service gets. All on for a new service.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Events {
    pub finished: bool,
    pub progress: bool,
    pub failed: bool,
    pub cancelled: bool,
    pub paused: bool,
    pub alarm: bool,
    pub stuck: bool,
    pub bed_cool: bool,
    pub maintenance: bool,
    pub plug: bool,
}
impl Default for Events {
    fn default() -> Self {
        Self { finished: true, progress: true, failed: true, cancelled: true, paused: true, alarm: true, stuck: true, bed_cool: true, maintenance: true, plug: true }
    }
}

/// A configured service, kept in settings.json (secrets aside).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Notifier {
    #[serde(default)]
    pub id: String,
    pub kind: String,
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub events: Events,
    /// Values of the kind's non-secret fields.
    #[serde(default)]
    pub config: HashMap<String, String>,
}
fn yes() -> bool {
    true
}

pub fn kind(id: &str) -> Option<Kind> {
    kinds().into_iter().find(|k| k.id == id)
}

/// Checks a service with its secrets (already merged with the stored ones). Drops unknown or misplaced keys.
pub fn validate(n: &mut Notifier, secrets: &mut HashMap<String, String>) -> Result<(), String> {
    let k = kind(&n.kind).ok_or("unknown notification service")?;
    if n.name.trim().is_empty() {
        n.name = k.label.to_string();
    }
    n.config.retain(|key, v| k.fields.iter().any(|f| f.key == key && f.input != Secret) && !v.trim().is_empty());
    secrets.retain(|key, v| k.fields.iter().any(|f| f.key == key && f.input == Secret) && !v.trim().is_empty());
    for f in &k.fields {
        let v = if f.input == Secret { secrets.get(f.key) } else { n.config.get(f.key) }.map(|v| v.trim()).unwrap_or("");
        if v.is_empty() {
            if f.required {
                return Err(format!("{}: {} is required", k.label, f.label));
            }
            continue;
        }
        let url_like = f.input == Input::Url || f.key.contains("url") || f.key == "endpoint";
        if url_like && f.key != "urls" && !(v.starts_with("https://") || v.starts_with("http://")) {
            return Err(format!("{}: {} must start with https:// (or http://)", k.label, f.label));
        }
        if f.input == Input::Select && !f.options.iter().any(|(o, _)| *o == v) {
            return Err(format!("{}: pick a {}", k.label, f.label));
        }
    }
    if n.kind == "discord" {
        let u = secrets.get("webhook_url").map(String::as_str).unwrap_or("");
        if !u.starts_with("https://discord.com/api/webhooks/") && !u.starts_with("https://discordapp.com/api/webhooks/") {
            return Err("That doesn't look like a Discord webhook URL (https://discord.com/api/webhooks/…)".into());
        }
    }
    Ok(())
}

pub struct Msg<'a> {
    pub title: &'a str,
    pub body: &'a str,
    /// Event name for the webhook (finished, failed, test, …).
    pub event: &'a str,
    pub photo: Option<&'a [u8]>,
}

/// A field's value: config, then secrets, then the kind's default.
struct Vals<'a> {
    n: &'a Notifier,
    s: &'a HashMap<String, String>,
    k: Kind,
}
impl Vals<'_> {
    fn get(&self, key: &str) -> String {
        let v = self.n.config.get(key).or_else(|| self.s.get(key)).map(|v| v.trim().to_string()).unwrap_or_default();
        if !v.is_empty() {
            return v;
        }
        self.k.fields.iter().find(|f| f.key == key).map(|f| f.default.to_string()).unwrap_or_default()
    }
    fn base(&self, key: &str) -> String {
        self.get(key).trim_end_matches('/').to_string()
    }
}

/// Sends one alert through one service.
pub async fn send(http: &reqwest::Client, n: &Notifier, secrets: &HashMap<String, String>, m: &Msg<'_>) -> Result<(), String> {
    use reqwest::multipart::{Form, Part};
    use serde_json::json;
    let k = kind(&n.kind).ok_or("unknown notification service")?;
    let label = k.label;
    let v = Vals { n, s: secrets, k };
    let text = if m.body.is_empty() { m.title.to_string() } else { format!("{}\n{}", m.title, m.body) };
    let jpg = |name: &str| Part::bytes(m.photo.unwrap_or_default().to_vec()).file_name(name.to_string()).mime_str("image/jpeg").unwrap();
    let req = match n.kind.as_str() {
        "discord" => {
            let content = if m.body.is_empty() { format!("**{}**", m.title) } else { format!("**{}**\n{}", m.title, m.body) };
            let payload = json!({ "content": content });
            let hook = v.get("webhook_url");
            match m.photo {
                Some(_) => http.post(hook).multipart(Form::new().text("payload_json", payload.to_string()).part("files[0]", jpg("camera.jpg"))),
                None => http.post(hook).json(&payload),
            }
        }
        "ntfy" => {
            let mut r = http.post(v.base("server")).json(&json!({
                "topic": v.get("topic"), "title": m.title, "message": if m.body.is_empty() { m.title } else { m.body },
                "priority": v.get("priority").parse::<u8>().unwrap_or(4), "tags": ["makermon"],
            }));
            let token = v.get("token");
            if let Some((user, pass)) = token.split_once(':').filter(|_| !token.starts_with("tk_")) {
                r = r.basic_auth(user, Some(pass));
            } else if !token.is_empty() {
                r = r.bearer_auth(token);
            }
            r
        }
        "telegram" => {
            let base = format!("{}/bot{}", v.base("server"), v.get("bot_token"));
            match m.photo {
                // Captions are capped at 1024 characters.
                Some(_) => http.post(format!("{base}/sendPhoto")).multipart(
                    Form::new().text("chat_id", v.get("chat_id")).text("caption", text.chars().take(1024).collect::<String>()).part("photo", jpg("camera.jpg")),
                ),
                None => http.post(format!("{base}/sendMessage")).json(&json!({ "chat_id": v.get("chat_id"), "text": text })),
            }
        }
        "pushover" => {
            let mut form = Form::new()
                .text("token", v.get("app_token"))
                .text("user", v.get("user_key"))
                .text("title", m.title.to_string())
                .text("message", if m.body.is_empty() { m.title.to_string() } else { m.body.to_string() })
                .text("priority", v.get("priority"));
            let device = v.get("device");
            if !device.is_empty() {
                form = form.text("device", device);
            }
            if m.photo.is_some() {
                form = form.part("attachment", jpg("camera.jpg"));
            }
            http.post("https://api.pushover.net/1/messages.json").multipart(form)
        }
        "gotify" => http.post(format!("{}/message", v.base("server"))).header("X-Gotify-Key", v.get("app_token"))
            .json(&json!({ "title": m.title, "message": m.body, "priority": v.get("priority").parse::<u8>().unwrap_or(8) })),
        "slack" => http.post(v.get("webhook_url")).json(&json!({ "text": format!("*{}*\n{}", m.title, m.body) })),
        "google_chat" => http.post(v.get("webhook_url")).json(&json!({ "text": format!("*{}*\n{}", m.title, m.body) })),
        "teams" => http.post(v.get("webhook_url")).json(&json!({
            "type": "message",
            "attachments": [{
                "contentType": "application/vnd.microsoft.card.adaptive",
                "content": {
                    "$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.4",
                    "body": [
                        { "type": "TextBlock", "text": m.title, "weight": "Bolder", "size": "Medium", "wrap": true },
                        { "type": "TextBlock", "text": m.body, "wrap": true },
                    ],
                },
            }],
        })),
        "matrix" => {
            let mut url = reqwest::Url::parse(&v.base("homeserver")).map_err(|_| "Matrix: homeserver must be a URL")?;
            let txn = crate::cams::hex(&crate::cams::random::<8>());
            url.path_segments_mut().map_err(|_| "Matrix: homeserver must be a URL")?
                .extend(["_matrix", "client", "v3", "rooms", &v.get("room_id"), "send", "m.room.message", &txn]);
            http.put(url).bearer_auth(v.get("access_token")).json(&json!({ "msgtype": "m.text", "body": text }))
        }
        "mattermost" => {
            let mut body = json!({ "text": format!("**{}**\n{}", m.title, m.body) });
            for key in ["channel", "username"] {
                let x = v.get(key);
                if !x.is_empty() {
                    body[key] = json!(x);
                }
            }
            http.post(v.get("webhook_url")).json(&body)
        }
        "rocket_chat" => {
            let mut body = json!({ "text": format!("*{}*\n{}", m.title, m.body) });
            let ch = v.get("channel");
            if !ch.is_empty() {
                body["channel"] = json!(ch);
            }
            http.post(v.get("webhook_url")).json(&body)
        }
        "home_assistant" => http.post(format!("{}/api/services/notify/{}", v.base("url"), v.get("service").trim_start_matches("notify.")))
            .bearer_auth(v.get("token")).json(&json!({ "title": m.title, "message": m.body })),
        "pushbullet" => http.post("https://api.pushbullet.com/v2/pushes").header("Access-Token", v.get("access_token"))
            .json(&json!({ "type": "note", "title": m.title, "body": m.body })),
        "signal" => {
            let recipients: Vec<String> = v.get("recipients").split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
            let mut body = json!({ "message": text, "number": v.get("number"), "recipients": recipients });
            if let Some(p) = m.photo {
                body["base64_attachments"] = json!([crate::cams::b64(p)]);
            }
            http.post(v.get("url")).json(&body)
        }
        "bark" => {
            let mut body = json!({ "title": m.title, "body": m.body, "group": "MakerMon" });
            let sound = v.get("sound");
            if !sound.is_empty() {
                body["sound"] = json!(sound);
            }
            http.post(v.base("endpoint")).json(&body)
        }
        "webhook" => {
            let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let mut r = http.post(v.get("url")).json(&json!({ "title": m.title, "body": m.body, "event": m.event, "source": "makermon", "time": time }));
            let bearer = v.get("bearer");
            if !bearer.is_empty() {
                r = r.bearer_auth(bearer);
            }
            r
        }
        "apprise" => return apprise(&v.get("urls"), m).await,
        _ => return Err(format!("{label}: not supported")),
    };
    let r = req.timeout(std::time::Duration::from_secs(20)).send().await.map_err(|e| format!("{label}: {}", e.without_url()))?;
    if r.status().is_success() {
        return Ok(());
    }
    let status = r.status();
    let detail: String = r.text().await.unwrap_or_default().chars().take(200).collect();
    Err(format!("{label}: {status} {}", detail.trim()))
}

/// The `apprise` command (Python), if installed. The GUI app's PATH is minimal on macOS, so the usual
/// install places are searched too.
fn apprise_bin() -> Option<std::path::PathBuf> {
    let name = if cfg!(windows) { "apprise.exe" } else { "apprise" };
    let mut dirs: Vec<std::path::PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(std::path::PathBuf::from));
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from) {
        dirs.push(home.join(".local/bin"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

async fn apprise(urls: &str, m: &Msg<'_>) -> Result<(), String> {
    let bin = apprise_bin().ok_or("Apprise isn't installed (pip install apprise), or not on the PATH")?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("-t").arg(m.title).arg("-b").arg(if m.body.is_empty() { m.title } else { m.body }).arg("--").args(urls.split_whitespace());
    cmd.kill_on_drop(true).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let out = tokio::time::timeout(std::time::Duration::from_secs(60), cmd.output()).await
        .map_err(|_| "Apprise: timed out".to_string())?
        .map_err(|e| format!("Apprise: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!("Apprise: {}", err.lines().last().unwrap_or("failed").trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_sound() {
        let ks = kinds();
        let mut ids: Vec<_> = ks.iter().map(|k| k.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ks.len(), "duplicate kind id");
        for k in &ks {
            assert!(k.fields.iter().any(|f| f.required), "{} has no required field", k.id);
            for f in k.fields.iter().filter(|f| f.input == Input::Select) {
                assert!(f.options.iter().any(|(o, _)| *o == f.default), "{}.{} default not an option", k.id, f.key);
            }
        }
    }

    #[test]
    fn validates() {
        let mut n = Notifier { id: String::new(), kind: "ntfy".into(), name: " ".into(), enabled: true, events: Events::default(), config: HashMap::new() };
        let mut s = HashMap::new();
        assert!(validate(&mut n.clone(), &mut s.clone()).is_err()); // topic missing
        n.config.insert("topic".into(), "shop".into());
        n.config.insert("bogus".into(), "x".into());
        n.config.insert("priority".into(), "9".into());
        assert!(validate(&mut n.clone(), &mut s.clone()).is_err()); // not an option
        n.config.insert("priority".into(), "5".into());
        n.config.insert("server".into(), "ntfy.example.com".into());
        assert!(validate(&mut n.clone(), &mut s.clone()).unwrap_err().contains("https://"));
        n.config.remove("server");
        s.insert("token".into(), "tk_abc".into());
        s.insert("topic".into(), "wrong place".into());
        validate(&mut n, &mut s).unwrap();
        assert_eq!(n.name, "ntfy"); // blank name → the kind's
        assert!(!n.config.contains_key("bogus") && !s.contains_key("topic") && s.contains_key("token"));

        let mut d = Notifier { kind: "discord".into(), ..n.clone() };
        d.config.clear();
        let mut ds = HashMap::from([("webhook_url".to_string(), "https://example.com/x".to_string())]);
        assert!(validate(&mut d, &mut ds).is_err());
    }

    #[test]
    fn defaults_fill_in() {
        let n = Notifier { id: "1".into(), kind: "ntfy".into(), name: "n".into(), enabled: true, events: Events::default(), config: HashMap::from([("topic".to_string(), "t".to_string())]) };
        let s = HashMap::new();
        let v = Vals { n: &n, s: &s, k: kind("ntfy").unwrap() };
        assert_eq!((v.base("server").as_str(), v.get("priority").as_str(), v.get("topic").as_str()), ("https://ntfy.sh", "4", "t"));
    }

    #[test]
    fn old_settings_events_still_parse() {
        let e: Events = serde_json::from_str(r#"{"paused":false}"#).unwrap();
        assert!(!e.paused && e.failed);
    }
}
