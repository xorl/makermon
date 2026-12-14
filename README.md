<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="branding/png/makermon-wordmark.png">
    <img src="branding/png/makermon-wordmark-light.png" alt="MakerMon" width="480">
  </picture>
</p>

# MakerMon

Desktop monitor (Tauri 2 + Svelte) for Bambu Lab P1S (LAN mode), Klipper/Moonraker printers such as the Snapmaker U1, and CNC machines, watched through the sender that runs them (gSender, CNCjs, Universal Gcode Sender, OpenBuilds CONTROL, bCNC) or straight from a FluidNC / GRBL 1.1 controller. It sends desktop notifications, and push alerts through Discord, ntfy, Telegram, Pushover and other services you set up, when a job finishes, fails, is cancelled, pauses, or (CNC) alarms.

```sh
npm install
npm run tauri dev      # develop
npm run tauri build    # .app/.dmg on macOS, .msi/.exe on Windows
cd src-tauri && cargo test
```

## Machines

| Kind | How it connects | You need |
|---|---|---|
| Bambu P1S | MQTT over TLS on port 8883 (user `bblp`), camera over TLS on port 6000 | IP, serial number, LAN access code (on the printer: Settings → Network). Discovered automatically over SSDP (UDP 2021). |
| Klipper (U1/Fluidd) | Moonraker HTTP, polled every 3 s; camera = Fluidd's first webcam snapshot, looked up once (again after a failure or 10 min) so camera traffic goes straight to the camera, not through Moonraker | URL, e.g. `http://ip:7125` (or `http://ip` through Fluidd). Found by scanning the local /24 network. |
| CNC through its sender | The sender's own remote / pendant server on the PC that runs the machine (see below). Listens only | the sender and the PC's address, e.g. `192.168.1.20:8000`. Added by hand. |
| FluidNC | Telnet on port 23; sends only the `?` status query (every 0.5 s while something's happening, every 2 s at rest, to go easy on the ESP32), so it can watch a job gSender is streaming | host (`fluidnc.local` or IP). Jobs run from its SD card / flash report `SD:<percent>,<file>`, so they get the file name, progress, time left and a real finished-or-cancelled result. Streamed jobs work like GRBL below. Added by hand (see below). |
| GRBL 1.1 | TCP (telnet bridge such as grblHAL or ESP3D, usually port 23; Genmitsu's ESP32 Wi-Fi controller uses 10086, picked by its own type in the add form) or UDP; sends only the `?` status query | host and port. Run → Idle after ≥30 s counts as "finished" (`MIN_JOB` in `printers.rs`). A CNC's snapshot camera (often an ESP32-CAM) is polled at most twice a second in live view. |

### CNC through its sender (recommended)

A GRBL controller takes one connection. Most ESP32 Wi-Fi controllers (Genmitsu, ESP3D) allow only one client, so while MakerMon is connected straight to the controller, gSender can't connect, and the other way round. Watching through the sender avoids that: the sender keeps the controller, and MakerMon reads the job from the sender's remote-access server. It sends the machine nothing, so the machine's page has no controls for these machines: run it from the sender.

| Sender | Remote access | Turn it on | MakerMon gets |
|---|---|---|---|
| [gSender](https://github.com/Sienci-Labs/gsender) | Remote Mode: phone and tablet UI, socket.io | Settings → Remote Mode on; use the address it shows (port 8000 by default). A machine gSender reaches over Wi-Fi or Ethernet also needs its IP in **machine**: gSender's port list doesn't show network machines | state, file, progress, time left, position, feed, spindle |
| [CNCjs](https://github.com/cncjs/cncjs) | web UI, socket.io | start it with `--allow-remote-access` (or run MakerMon on the same PC, `127.0.0.1:8000`); give a user name and password if it has users | state, file, progress, time left, position, feed, spindle |
| [Universal Gcode Sender](https://github.com/winder/Universal-G-Code-Sender) | web pendant, HTTP | start the web pendant (port 8080 by default) | state, file, progress, time left, position, feed, spindle |
| [OpenBuilds CONTROL](https://github.com/OpenBuilds/OpenBuilds-CONTROL) | always on, port 3000, socket.io | allow port 3000 through the PC's firewall | state, progress (lines sent), position, feed, spindle |
| [bCNC](https://github.com/vlachoudis/bCNC) | web pendant, HTTP | start the pendant and turn off local-only | state and position; no progress, so a run of ≥30 s that ends counts as finished |
| Candle | none | can't be watched: use a direct connection | |

How it listens: gSender gets `addclient` and CNCjs gets `attach` (in releases before `attach`, `open` on the port the sender already has open, which only adds a listener). Both add MakerMon as a listener on the port the sender already has open; MakerMon never opens a port itself. Until it has joined, MakerMon asks again every 2 s; gSender ignores `addclient` for a port it doesn't have open. UGS and bCNC are read with HTTP status requests, once a second during a job and every 3 s at rest. OpenBuilds pushes its status to every client.

A direct connection to the controller is still there, for FluidNC jobs run from its SD card, or a machine you never run from a sender.

CNC machines are always added by hand: **scan network** never connects to them. They're ESP32 controllers, and a probe opening a second telnet connection could take the one slot an ESP3D bridge allows and knock gSender off mid-job.

The config page lists each machine with its address and port. **[ edit ]** changes its name, address, port or access code in place, for example moving a CNC from port 23 to 10086. A CNC can also switch between FluidNC, Genmitsu and GRBL. The machine keeps its job history, run hours, maintenance, macros, plugs and extra camera. A printer's type can't change: remove it and add it again.

Every machine can also have one **extra camera**, see [Extra camera](#extra-camera).

## Progress alerts

Config → Notifications: **disabled** (no job alerts at all), **finish only (100%)** (the default), or **progress marks**: tick 25/50/75/100% or add any other mark. 100% is the "finished" alert. Failures, cancels, pauses and CNC alarms always notify. Marks only fire while a job is running and being watched, so opening the app at 60% doesn't replay 25 and 50. Saved in `settings.json` next to `devices.json`.

Desktop alerts use the OS notification centre: Notification Center on macOS, toasts in Windows notification center (Win+N) on Windows. In dev builds they show up as from Terminal (macOS) or PowerShell (Windows); the installed app shows as MakerMon. Windows Do Not Disturb / Focus hides them.

**Walk-away alerts** (on by default, each adjustable or off):
- **Bed cooled:** after a job, "bed cooled to 34°, ready to remove the part" once the bed drops below 35 °C. Only jobs that heated the bed past that (+5 °C) count, so cold-plate prints and CNC jobs never alert.
- **Stuck job:** a running job that shows no progress for 30 min. Progress %, layer and (GRBL) position all count as movement, so a long Bambu print with slow whole-% steps doesn't false-alarm while layers advance.

**Stalled sender** (gSender, CNCjs): a job the sender shows as running, but whose sent and received G-code line counts haven't moved for 60 s. This happens when a controller's Wi-Fi module stops answering: the sender keeps saying "running" and shows no error. The machine's panel shows a warning, and an alert goes out through each service's **stuck** switch. Both name the line it stopped at (the last one the controller acknowledged), for the sender's start-from-line. A job the sender pauses names its line too, with the sender's reason: "paused at line 76580 of 144814: error:2 (Bad number format)" (the controller rejected a line), or M0 / M6 for a program pause or tool change. Both clear once lines move again or the job ends. A paused job, or one with every line acknowledged (the controller is finishing its last moves), never counts. A single very slow, long move can hold the counts still too; if that false-alarms, raise the time (10-3600 s) under Config → walk-away alerts, or untick it. A change applies at once, without reconnecting.

**Notification services** send the same alerts to your phone or chat. Under Config → **add notification service**, pick one and fill in the form. You can add as many as you like, including several of one kind (two Discord channels, say), and each gets its own box with:
- **send alerts here**, to pause a service without deleting it
- which alerts it gets (job finished, progress marks, failed, cancelled, paused, CNC alarm, stuck, bed cooled, maintenance due, smart plug failed), all on for a new service; desktop alerts aren't affected
- **test**, and the last error if a send failed.

| Service | Photo | What you need |
|---|---|---|
| Discord | ✓ | channel webhook URL |
| ntfy | | topic (ntfy.sh or your own server), optional token |
| Telegram | ✓ | bot token (from @BotFather) and chat ID |
| Pushover | ✓ | user key and application token |
| Gotify | | server and application token |
| Slack, Google Chat, Mattermost, Rocket.Chat | | incoming webhook URL |
| Microsoft Teams | | Workflows "when a webhook request is received" URL |
| Matrix | | homeserver, room ID and access token |
| Home Assistant | | URL, long-lived token and notify service (e.g. `mobile_app_my_phone`) |
| Pushbullet | | access token |
| Signal | ✓ | a [signal-cli-rest-api](https://github.com/bbernhard/signal-cli-rest-api) server |
| Bark (iOS) | | push URL from the app |
| Webhook | | any URL; receives `{title, body, event, source, time}` as JSON |
| Apprise | | [Apprise](https://github.com/caronc/apprise) installed (`pip install apprise`): email, SMS and 100+ more services by URL |

The list follows [Uptime Kuma's notification providers](https://github.com/louislam/uptime-kuma/tree/master/server/notification-providers). Finish, fail, cancel, pause, alarm and stuck alerts carry a camera photo on services marked ✓, when the camera answers within 10 s (a P1S already being watched elsewhere just gets the text). Turning notifications off silences every service. Tokens and webhook URLs are kept in the system keychain; editing a service leaves a secret box empty to keep the stored one. A Discord webhook saved by an older version becomes a Discord service automatically, with its switches. GRBL reports no progress, so only 100% (job done) applies to it; FluidNC jobs run from its SD card do report progress.

On macOS MakerMon opts out of App Nap, so a hidden window doesn't slow its checks down. The Mac can still sleep normally; nothing runs while it's asleep.

## Tray icon

Config → **tray**. It lists each device with its state, % and time left, plus Show and Quit. Click a device to open its controls.

- **macOS:** the icon sits in the menu bar, with the % of running prints next to it, and the Dock icon goes away.
- **Windows:** the icon sits in the system tray. Hovering shows the summary. Left-click opens MakerMon and right-click opens the menu. New tray icons may land in the overflow (^) area; drag it onto the taskbar to keep it visible.

With the tray on, the window's close button only hides MakerMon, so it keeps watching and notifying. Use **Quit** in the tray to exit. Turning the tray off brings the window back.

**Startup** (same section): **start MakerMon when I log in** adds a login item on macOS (System Settings → General → Login Items) or a startup app on Windows. **start minimized** opens MakerMon in the tray only, or minimized to the Dock/taskbar when the tray is off. If you remove the login item in the OS, the checkbox follows. Turn it on from the installed app, not `npm run tauri dev`, or the login item points at the dev build.

**Updates:** 30 s after launch, and then once a day, MakerMon checks GitHub for a newer published release. Drafts and pre-releases don't count. A new version shows a banner with **download** (it opens the release page) and one notification per release. It doesn't install anything by itself. Config → **updates** has the on/off switch and **check now**; the tray menu has **Check for Updates…**, which changes to **Download MakerMon vX…** once a release is found and answers with a notification. The repo has to be public for the check to see releases; while it's private the check quietly finds nothing.

## Controls (click a device on the dashboard)

- **Job:** pause / resume / stop (stop asks for a second click). Klipper also has E-STOP.
- **Motion:** jog X/Y/Z with a chosen step and feed, home; GRBL also has `$X` unlock.
- **Thermal (printers):** nozzle/bed targets and presets.
- **Machine:**
  - Bambu: chamber light, speed level.
  - Klipper: speed %, firmware restart.
  - GRBL: feed/spindle overrides, soft reset.
- **Console:** send one G-code line at a time.
- A CNC watched through its sender has no controls here: run it from the sender.
- A machine with a connection error has **[ retry ]** next to the message, to reconnect now instead of waiting.
- **Camera:** the control page shows the full-frame-rate feed: the P1S's own stream, Fluidd's MJPEG `stream_url`, or a GRBL camera URL (MJPEG streams run at full rate; plain JPEG URLs are polled at up to 10 fps). A dropped feed retries after 2, 4, 8, 16 and 30 s, then stops and offers **retry camera** after a 15 s cooldown, so a busy camera isn't hammered. The P1S allows only one camera viewer at a time, so Bambu Studio or Handy watching it causes `Connection reset by peer`.

- **Macros:** named buttons that send G-code one line at a time (park, probe Z, cooldown, or a Klipper macro name). Each line passes the same safety rule as the console and the run stops at the first refused line.
- **Upkeep:** run hours are counted while a job is running (paused time doesn't count). Add tasks such as "lube rails every 200 h"; a notification fires when one is due, the dashboard card shows it, and **done** resets it. You can set the hours once if the machine already has time on it.
- **Smart plugs:** rules such as "when the job starts → Shelly 192.168.1.40 on" or "when the job ends → off after 60 s" (dust collector run-on), or "job fails / alarm → off" to cut power. Supports Shelly Gen2/3/4 (Plus, Pro), Shelly Gen1, Tasmota, TP-Link Kasa plugs that switch without a login (e.g. HS103, HS105, EP10, KP115, KP125; not Tapo or the Matter "M" models), WiZ plugs (including Philips "connected by WiZ"; turn on "Allow local communication" in the WiZ app), and any URL fetched with GET (e.g. a Home Assistant webhook that allows GET). It only uses relay 0; use a custom URL for other channels. A delayed rule is skipped if the job state flipped back in the meantime. A plug that fails to switch sends a notification. **test** switches a plug immediately.

Dashboard → **live grid** streams every camera at once. The P1S allows only one viewer, so Bambu Studio or Handy will lose its feed.

All of this is saved per device in `shop.json` next to `devices.json`. Run hours are saved when a job stops and every minute while one runs, so a power cut loses at most a minute.

Safety rule (in `printers::check`): jog, home, unlock and console G-code are refused while a job is running. On GRBL, extra lines would also break gSender's stream. Pause, resume, stop and overrides always work. Commands are refused while a device is offline, so nothing queues up to run later.

Bambu: recent firmware only accepts LAN control commands with LAN Only and Developer Mode turned on.

## Extra camera

Each machine's page has an **extra camera** box: one more camera per machine, such as one on the bed or the bit, or the only camera of a CNC.

- **ONVIF:** enter the camera's address (or use **find onvif cameras**, a WS-Discovery search of the LAN) plus its username and password. MakerMon asks the camera for its stream and snapshot addresses. Live view uses the second profile (usually the low-resolution substream) to save CPU; thumbnails and alert photos use the camera's snapshot, which needs no decoding.
- **RTSP:** the stream URL, e.g. `rtsp://192.168.1.80:554/stream2`, with the username and password in their own fields. A substream is lighter than the full-resolution stream.
- **HTTP:** a JPEG snapshot URL or an MJPEG stream.

The password is stored in the system keychain with the other secrets. If the machine has a camera of its own, both show on its page, and **use for thumbnails and alert photos** picks which one is used for those; a machine without its own camera uses the extra one.

RTSP video is decoded by an **ffmpeg bundled with MakerMon**, so nothing needs installing. It's built by `scripts/build-ffmpeg.sh` from the official source, pinned and checksum-checked in `scripts/ffmpeg.env`, with only what a camera needs (RTSP/RTP in, H.264/H.265/MJPEG decoding, scaling, JPEG out): a few MB, LGPL-only, and little attack surface. Release builds use only that copy, never an older system ffmpeg; `npm run tauri dev` falls back to one on the PATH or from Homebrew.

**Updating ffmpeg** (do it for security releases): set the new version and its SHA-256 in `scripts/ffmpeg.env` (check the release's signature first, as described there), commit, and run the release workflow; CI rebuilds it. Locally, `npm run build:mac` builds it too (first time a few minutes, then cached by version).

## macOS signing (fewer Keychain prompts)

Builds are signed with the self-signed certificate **segv.net Maker Builder** in the login keychain. It's general-purpose, valid until 2036, and can sign any app. A stable signature means Keychain's **Always Allow** and the Local Network permission survive rebuilds.

- `npm run tauri dev`: re-signed automatically by `src-tauri/scripts/dev-sign.sh` (the cargo runner).
- Local release build: `npm run build:mac` (Apple Silicon `.app` + `.dmg`, signed).
- Plain `npm run tauri build` falls back to ad-hoc signing (`signingIdentity: "-"` in `tauri.conf.json`), so Keychain asks again after each rebuild.
- Another certificate: set `MAKERMON_SIGN_IDENTITY`.

macOS lists the certificate as "not trusted". That's expected for a self-signed certificate and doesn't stop code signing. It doesn't get past Gatekeeper for other people either: that needs a paid Apple Developer ID and notarization.

**GitHub releases with the same certificate (optional):**

1. In Keychain Access → login → My Certificates, right-click **segv.net Maker Builder** → Export → `.p12`, with a password.
2. Run `base64 -i cert.p12 | pbcopy`, then delete the `.p12` file.
3. In repo Settings → Secrets → Actions, add `APPLE_CERTIFICATE` (paste) and `APPLE_CERTIFICATE_PASSWORD`.

The release workflow then signs the macOS build with it. Without the secrets it signs ad-hoc.

## Job history

The **HISTORY** tab lists every job as it ends, for every machine: when it ended, the file, run time (paused time doesn't count) and the result (finished, failed, cancelled, alarm, stopped, interrupted). Filter by machine and range (7 / 30 / 90 / 365 days) to see:

- totals: jobs, run hours, % finished, average job length
- a run-hours-per-day bar chart (hover a day for its hours and job count)
- a per-machine table when showing all machines

**export csv** saves `makermon-history.csv` to your Downloads folder, and **clear** (asks twice) deletes the history. It's kept in `history.jsonl` next to `devices.json`, one line per job. Jobs that MakerMon started watching mid-way, or lost sight of for a while, are marked `+`, because only the part it saw is counted.

**Power cuts:** the job in progress is saved to `jobs.json` when it starts and every minute while it runs (run hours in `shop.json` too), so a power cut or crash loses at most a minute. After a restart, or when a machine comes back online:
- still running the same file: it's the same job, carried on (marked `+`)
- showing finished / failed / cancelled for that file: recorded with that result
- anything else (powered back up idle, or running a different file): recorded as **interrupted**, ending when it was last seen running
- a machine that stays offline for 24 h has its job closed as interrupted.

Files are written to a temporary file and then renamed over the old one, so a power cut mid-save can't leave a half-written file. A job's hours count on the day it ended. Nothing from before this version is recorded.

## Projects

The **PROJECTS** tab tracks what's left to print. A project is a list of files and how many of each you need. Paste the file and qty columns straight from a spreadsheet, or type one per line: `file, qty, parts per job, done`. "Parts per job" is for plates that make several parts; "done" is for parts made before or without MakerMon.

When a job finishes, MakerMon counts it toward the project that lists its file, with nothing to click:
- names match without folders, extensions (`.gcode`, `.3mf`, `.gcode.3mf`, `.nc`, …) or case, and slicer suffixes such as `bracket_PLA_1h20m` count as `bracket`
- if several projects list the file, the oldest one that still needs it gets the job; an extra beyond every project's qty goes to the oldest
- failed, cancelled and interrupted jobs are tagged with the project (they show in HISTORY and on its sheet) but count nothing
- untick **taking jobs** to archive a project: it keeps its counts and stops collecting jobs.

A finished project sends one "Project … complete" notification (when notifications are on). Counts live in `projects.json`, so clearing the history doesn't reset them.

### Google Sheets

Each project can log its jobs to a Google Sheet of yours. MakerMon never signs in to Google: a small Apps Script that you deploy from your own sheet receives the rows.

1. Under the project, click **[ sheet ] → copy setup script**.
2. In the Google Sheet: **Extensions → Apps Script**, paste over everything, save.
3. **Deploy → New deployment → Web app**, Execute as **Me**, Who has access **Anyone**, then Deploy and allow access. Google warns that it "hasn't verified this app": it's your own script, so choose Advanced → Go to….
4. Paste the web app URL (`https://script.google.com/macros/s/…/exec`) into MakerMon and click **link**. The test fills in the progress tab.

The script adds two tabs:
- **MakerMon history**: a row per job of the project (ended, project, machine, file, match key, run minutes, result, job ID). A retried send never adds a duplicate.
- **MakerMon progress**: the project's files with qty, done and remaining.

To show progress in your own list, look the file up in the progress tab, e.g. `=IFERROR(INDEX('MakerMon progress'!E:E, MATCH(A2, 'MakerMon progress'!B:B, 0)), 0)`. The file is written as it appears in the project.

The script rejects requests without the project's secret, which is stored in the system keychain. Rows that can't be sent (no internet, sheet unavailable) wait in `sheet_outbox.json` and are retried every minute; any error shows on the project. Some company Google Workspace accounts don't allow "Anyone" web apps; personal Google accounts do. Each project has its own secret, so link each project to its own sheet.

## Error messages

- **Bambu:** `print_error` and HMS codes are translated using Bambu Lab's public code list (`e.bambulab.com/query.php`). It is fetched at launch and cached in the app cache folder, so it still works on a LAN-only network after one online run.
- **Klipper:** shows Moonraker's error text and Klipper's shutdown message.
- **GRBL:** `ALARM:n` / `error:n` are translated with the v1.1 code tables, built into the app (explanations in our own words).

## Themes

Pick one under Config → Appearance: Vesper (default; [raunofreiberg/vesper](https://github.com/raunofreiberg/vesper), MIT), Matrix, Amber CRT, Dracula, Nord, Gruvbox, Catppuccin, Tokyo Night or Solarized. They are CSS variables in `src/app.css`; to add a theme, copy a block there and add it to `THEMES` in `+page.svelte`.

## Where things are stored

- Job history: `history.jsonl`, jobs in progress: `jobs.json`, workshop extras: `shop.json`, projects: `projects.json`, rows waiting for Google Sheets: `sheet_outbox.json` (same folder).
- Device list: `devices.json` in the OS app-config folder (`~/Library/Application Support/com.makermon.app/` on macOS, `%APPDATA%\com.makermon.app\` on Windows). It contains no secrets.
- Secrets (Bambu access codes, Moonraker API keys, extra-camera passwords, notification service tokens and webhook URLs, Google Sheets script secrets) are kept in the OS credential store (macOS Keychain or Windows Credential Manager) as one item: service `makermon`, account `secrets`. Windows limits an item to 1280 characters, so there a long list continues in `secrets.1`, `secrets.2`, …. It's read once at launch, so macOS asks at most once per app build; older one-item-per-secret entries are moved into it automatically.

## Releases (GitHub Actions)

`.github/workflows/release.yml` builds the installers on GitHub, so nothing is uploaded by hand:

1. Bump `version` in `src-tauri/tauri.conf.json`, then commit and push to `main`.
2. Actions → **release** → **Run workflow** (on `main`). tauri-action creates the `vX.Y.Z` tag.
3. When both builds finish, a **draft** release appears with the macOS `.dmg` (Apple Silicon only) and the Windows `.msi` / `-setup.exe`. Try them, then click Publish.

Builds are cached as much as possible: Rust build output, node_modules, the Windows installer tools and the bundled ffmpeg (rebuilt only when `scripts/ffmpeg.env` changes; Windows' is cross-compiled on a Linux runner). The release runs from `main` and not from a tag push because a new tag can't read the previous release's cache. Caches unused for 7 days are deleted, so the first release after a break is a full build. The builds are unsigned: on macOS go to Privacy & Security → **Open Anyway**; on Windows choose SmartScreen → More info → **Run anyway**.

### Dependency updates

- **deps** (`.github/workflows/deps.yml`, Mondays and on demand) updates Rust and npm packages within the version ranges in `Cargo.toml` and `package.json`, so no major upgrades. It then runs the tests, regenerates `THIRD_PARTY_NOTICES.txt`, checks every shipped component's license, and runs `cargo audit` and `npm audit`. The result is one pull request, `deps/update`, with a report: what changed, any license changes, and whether the checks passed. If the checks fail, the title says so. Review it and merge.
- **licenses** (`.github/workflows/licenses.yml`, every pull request and dependency change on `main`) fails if a dependency's license isn't on the allowed list in `scripts/third-party-notices.py`, or if `THIRD_PARTY_NOTICES.txt` wasn't regenerated.

For the deps workflow to open pull requests, turn on Settings → Actions → General → **Allow GitHub Actions to create and approve pull requests**.

## License

MakerMon is free software under the [GNU General Public License v3.0 or later](LICENSE) (GPL-3.0-or-later).

- **Use it anywhere**, at home or in a business, on as many machines as you like, at no cost.
- **Change it and share it**, as long as what you distribute stays under the GPL, with its source code. Nobody can take MakerMon, close it up and sell it as their own.

MakerMon includes third-party software under other licenses (all of which allow this): FFmpeg (LGPL-2.1-or-later) and about 300 Rust and JavaScript libraries, mostly MIT and Apache-2.0. [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt) lists every one with its license text, and it's included in the installers next to `LICENSE`. It's generated by `scripts/third-party-notices.py`.

**Name and logo:** forks are welcome, but please give yours a different name and logo, so people don't mistake it for MakerMon or come here for support. The code is GPL; the MakerMon name and the artwork in `branding/` identify this project.

## Contributing

Contributions are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems privately, as described in [SECURITY.md](SECURITY.md). In short, sign off your commits (`git commit -s`) to confirm you have the right to submit them under the GPL.

## Inspiration

For my fiancée, Samantha. Without her, I wouldn't have done this.
