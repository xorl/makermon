# AGENTS.md

Rules for AI coding agents (Claude Code, Codex, Copilot, Cursor, Gemini and others) working on MakerMon. People
follow the same rules: they are also in [CONTRIBUTING.md](CONTRIBUTING.md). Where the two differ, this file is
right for agents.

## What this is

MakerMon is a desktop monitor for 3D printers and CNC machines on a local network: Bambu Lab P1S (MQTT, LAN
mode), Klipper/Moonraker (HTTP) and FluidNC/GRBL (telnet/UDP). Tauri 2 with a Rust backend (`src-tauri/src/`)
and one Svelte 5 page (`src/routes/+page.svelte`, runes: `$state`, `$derived`, snippets). GPL-3.0-or-later.

| File | What it does |
|---|---|
| `lib.rs` | Tauri commands, settings, secrets, persistence, alerts, job history glue |
| `printers.rs` | machine protocols, status parsing, polling, controls, safety checks |
| `cams.rs` | extra cameras: HTTP, RTSP (bundled ffmpeg), ONVIF |
| `notifiers.rs` | notification services: each kind's form fields and how it sends |
| `projects.rs` | projects and the Google Sheets link (Apps Script) |
| `shop.rs` | run hours, maintenance, macros, smart plugs, job tracking |
| `discover.rs` | network scan (Bambu SSDP, Moonraker); never CNC |
| `codes.rs`, `tray.rs` | error code texts; tray menu |

## Build and check

```sh
npm install
npm run tauri dev                                # run the app
npm run check                                    # Svelte / TypeScript
cd src-tauri && cargo test && cargo clippy       # Rust (the Rust build needs `npm run build` once first)
python scripts/third-party-notices.py --check    # licenses and THIRD_PARTY_NOTICES.txt
```

All of these must pass before a change is done. Report the real result: if something fails or was not run,
say so.

## Hard rules

1. **Never harm a machine or a job.** Printers and ESP32-based CNC controllers are easy to overload or
   interrupt.
   - Never probe or scan CNC controllers. They are added by hand.
   - Keep polling slow (see `POLL` / `IDLE_POLL` in `printers.rs`). Camera requests stay separate from status
     polling.
   - Send a machine only commands the user asked for. G-code goes through the safety checks in `printers.rs`;
     don't weaken them.
2. **Secrets** (access codes, API keys, tokens, webhook URLs, passwords) go through `set_secret` / `get_secret`
   into the OS credential store. Never put them in settings files, logs, error messages or test fixtures.
3. **Licenses.** Don't copy code from a project whose license isn't compatible with GPL-3.0-or-later, and never
   from closed-source software. Using a public API's documented formats is fine. When dependencies change, run
   `python scripts/third-party-notices.py` and commit `THIRD_PARTY_NOTICES.txt`. Don't edit `ALLOWED` in that
   script to let a new license through: that's the maintainer's decision.
4. **LF line endings** in every text file. On Windows, check `git ls-files --eol | grep crlf` prints nothing,
   and write files without CRLF conversion (in Python: `newline=''`).
5. **A crash or power cut must not lose or corrupt data.** Save JSON with `write_atomic`. A file that doesn't
   parse fails loudly; it is never silently replaced with an empty one.

## How the code is written

- Keep the UI streamlined: no pop-ups or confirmations for routine things. Errors show where they happened
  (on the panel, or the message bar). Destructive buttons use the two-click `confirmThen` pattern.
- A new Tauri command is registered in `generate_handler!` in `lib.rs`. A setting the backend owns is kept by
  `set_settings` (see `notifiers`, `notified_release`).
- A new notification service is one entry in `notifiers::kinds()` plus one branch in `notifiers::send()`. The
  UI builds its form from the fields.
- Add a unit test for logic that works without hardware: parsing, job tracking, matching, validation.
- Comments say why, not what. Match the existing style and naming. No new dependency without a reason.
- User-facing text: short, plain, specific. Say what happened and what to do.

## Pull requests

- Work on a branch and open a pull request. `main` only takes pull requests. Never merge your own PR, and
  never push to `main`.
- One topic per PR, small enough to review. Don't bump the version (releases do that), and don't commit build
  output (`build/`, `src-tauri/target/`, `src-tauri/binaries/`).
- **The person running the agent is the contributor.** They sign off each commit (`git commit -s`, the
  Developer Certificate of Origin), which an agent can't do for them, and they answer for the change. An agent
  may add a `Co-Authored-By` trailer for itself.
- In the PR, say what was tested and on which machines or services. Untested on real hardware is fine; say so.
- Fill in the pull request template.
