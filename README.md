# MakerMon

Desktop monitor (Tauri 2 + Svelte) for Bambu Lab P1S (LAN mode), Klipper/Moonraker printers such as the Snapmaker U1, and network-connected GRBL 1.1 CNC machines. It sends desktop notifications and, if you set it up, Discord messages when a job finishes, fails, is cancelled, pauses, or (CNC) alarms.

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
| Klipper (U1/Fluidd) | Moonraker HTTP, polled every 3 s; camera = Fluidd's first webcam snapshot | URL, e.g. `http://ip:7125` (or `http://ip` through Fluidd). Found by scanning the local /24 network. |
| GRBL 1.1 | TCP (telnet bridge such as FluidNC, grblHAL or ESP3D, usually port 23) or UDP; sends only the `?` status query | host and port. Run → Idle after ≥30 s counts as "finished" (`MIN_JOB` in `printers.rs`). |

## Progress alerts

Config → Notifications: **disabled** (no job alerts at all), **finish only (100%)** (the default), or **progress marks**: tick 25/50/75/100% or add any other mark. 100% is the "finished" alert. Failures, cancels, pauses and CNC alarms always notify. Marks only fire while a job is running and being watched, so opening the app at 60% doesn't replay 25 and 50. Saved in `settings.json` next to `devices.json`.

Desktop alerts use the OS notification centre: Notification Center on macOS, toasts in Windows notification center (Win+N) on Windows. In dev builds they show up as from Terminal (macOS) or PowerShell (Windows); the installed app shows as MakerMon. Windows Do Not Disturb / Focus hides them.

Discord is an optional extra on top: once a webhook is saved, tick **post alerts to discord** to send the same alerts there too. It's switched separately, so you can keep the webhook stored but pause posting. Turning notifications off silences Discord too. GRBL reports no progress, so only 100% (job done) applies to it.

## Tray icon

Config → Appearance → **tray icon**. It lists each device with its state, % and time left, plus Show and Quit. Click a device to open its controls.

- **macOS:** the icon sits in the menu bar, with the % of running prints next to it, and the Dock icon goes away.
- **Windows:** the icon sits in the system tray. Hovering shows the summary. Left-click opens MakerMon and right-click opens the menu. New tray icons may land in the overflow (^) area; drag it onto the taskbar to keep it visible.

With the tray on, the window's close button only hides MakerMon, so it keeps watching and notifying. Use **Quit** in the tray to exit. Turning the tray off brings the window back.

## Controls (click a device on the dashboard)

- **Job:** pause / resume / stop (stop asks for a second click). Klipper also has E-STOP.
- **Motion:** jog X/Y/Z with a chosen step and feed, home; GRBL also has `$X` unlock.
- **Thermal (printers):** nozzle/bed targets and presets.
- **Machine:**
  - Bambu: chamber light, speed level.
  - Klipper: speed %, firmware restart.
  - GRBL: feed/spindle overrides, soft reset.
- **Console:** send one G-code line at a time.

Safety rule (in `printers::check`): jog, home, unlock and console G-code are refused while a job is running. On GRBL, extra lines would also break gSender's stream. Pause, resume, stop and overrides always work. Commands are refused while a device is offline, so nothing queues up to run later.

Bambu: recent firmware only accepts LAN control commands with LAN Only and Developer Mode turned on.

## macOS: stop Keychain prompting on every dev build

Each `cargo`/`tauri dev` build gets a new ad-hoc signature, so Keychain treats it as a new app. `src-tauri/.cargo/config.toml` runs every build through `scripts/dev-sign.sh`, which re-signs it with a stable identity. One-time setup:

1. Open Keychain Access → Keychain Access menu → Certificate Assistant → Create a Certificate…
2. Name: `MakerMon Dev`, Identity Type: Self Signed Root, Certificate Type: **Code Signing** → Create.
3. Run the app and choose **Always Allow** on the next prompts (one per stored secret). Rebuilds won't ask again.

To use a different identity, set `MAKERMON_SIGN_IDENTITY`. Release builds should be signed with your real Developer ID (`bundle.macOS.signingIdentity` in `tauri.conf.json`).

## Error messages

- **Bambu:** `print_error` and HMS codes are translated using Bambu Lab's public code list (`e.bambulab.com/query.php`). It is fetched at launch and cached in the app cache folder, so it still works on a LAN-only network after one online run.
- **Klipper:** shows Moonraker's error text and Klipper's shutdown message.
- **GRBL:** `ALARM:n` / `error:n` are translated with the official v1.1 tables, built into the app.

## Themes

Pick one under Config → Appearance: Matrix (default), Amber CRT, Dracula, Nord, Gruvbox, Catppuccin, Tokyo Night or Solarized. They are CSS variables in `src/app.css`; to add a theme, copy a block there and add it to `THEMES` in `+page.svelte`.

## Where things are stored

- Device list: `devices.json` in the OS app-config folder (`~/Library/Application Support/com.makermon.app/` on macOS, `%APPDATA%\com.makermon.app\` on Windows). It contains no secrets.
- Secrets (Bambu access codes, Moonraker API keys, the Discord webhook URL) are kept in the OS credential store: macOS Keychain or Windows Credential Manager, under the service name `makermon`.

## Releases (GitHub Actions)

`.github/workflows/release.yml` builds the installers on GitHub, so nothing is uploaded by hand:

1. Bump `version` in `src-tauri/tauri.conf.json`, then commit and push to `main`.
2. Actions → **release** → **Run workflow** (on `main`). tauri-action creates the `vX.Y.Z` tag.
3. When both builds finish, a **draft** release appears with the macOS `.dmg` (Apple Silicon only) and the Windows `.msi` / `-setup.exe`. Try them, then click Publish.

Builds are cached as much as possible: Rust build output, node_modules, and the Windows installer tools. The release runs from `main` and not from a tag push because a new tag can't read the previous release's cache. Caches unused for 7 days are deleted, so the first release after a break is a full build. The builds are unsigned: on macOS go to Privacy & Security → **Open Anyway**; on Windows choose SmartScreen → More info → **Run anyway**.
