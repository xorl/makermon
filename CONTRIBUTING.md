# Contributing to MakerMon

Thanks for helping. Bug reports, fixes, new machine support and new notification services are all welcome.

## License and sign-off

MakerMon is licensed under the [GNU GPL v3.0 or later](LICENSE). By contributing, you agree that your contribution is released under that license. You keep the copyright to your work.

Every commit needs a `Signed-off-by` line, which certifies the [Developer Certificate of Origin](https://developercertificate.org/): that you wrote the change, or otherwise have the right to submit it under the GPL. Git adds the line for you:

```sh
git commit -s -m "Add support for …"
```

Please don't submit code copied from projects whose license isn't compatible with GPL-3.0-or-later. If you adapt code from a compatible project (MIT, BSD, Apache-2.0, LGPL, GPL), say where it came from in the pull request and credit it in `scripts/licenses/credits.txt`.

After adding, removing or updating a dependency (Rust or npm), regenerate the notices that ship with the app and commit the result:

```sh
python scripts/third-party-notices.py   # rewrites THIRD_PARTY_NOTICES.txt
```

The **licenses** check on pull requests fails if a new dependency's license isn't one MakerMon can ship (see `ALLOWED` in that script), or if the notices file is out of date. Routine dependency bumps come as a weekly pull request from the **deps** workflow, so there's no need to send those.

## Using AI coding agents

AI-assisted contributions are welcome. Claude Code, Codex, Copilot, Cursor and similar tools read
[AGENTS.md](AGENTS.md), which holds the project's rules (Claude Code reaches it through `CLAUDE.md`).

You are the contributor, not the agent: read and understand the change before you open the pull request, sign
off your commits yourself, and say in the pull request what you tested. An agent may add a `Co-Authored-By`
trailer for itself.

## Getting started

You need Node.js 20+ and Rust (stable).

```sh
npm install
npm run tauri dev
```

The extra camera's RTSP/ONVIF view needs ffmpeg: `npm run ffmpeg` builds the bundled copy for your platform, or dev builds use one on your PATH.

## Before opening a pull request

```sh
npm run check                                  # Svelte / TypeScript
cd src-tauri && cargo test && cargo clippy     # Rust
```

- **Line endings are LF** in every text file (enforced by `.gitattributes` and `.editorconfig`). On Windows, make sure your editor and scripts don't write CRLF: `git ls-files --eol | grep crlf` should print nothing.
- **Be gentle with machines.** Printers and ESP32-based CNC controllers (FluidNC) are easy to overload. Keep polling slow, never probe CNC controllers automatically, and keep camera requests separate from status polling.
- **Secrets** (access codes, tokens, webhook URLs) go in the credential store through `set_secret`, never in the JSON settings files.
- Add a test for logic that can be tested without hardware (parsing, job tracking, matching).
- Mention in the pull request which machines or services you tested on.

## Adding a notification service

Services live in `src-tauri/src/notifiers.rs`. Add an entry to `kinds()` (its form fields, which are built into the UI automatically) and a branch in `send()`. Fields marked `Secret` are stored in the credential store.
