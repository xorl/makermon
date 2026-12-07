# Security

## Reporting a vulnerability

Please report security problems privately: on GitHub, open the **Security** tab of this repository and choose **Report a vulnerability**. Don't open a public issue for them.

Include what you found, how to reproduce it, and which MakerMon version and platform you used. You'll get a reply as soon as possible, and credit in the release notes if you'd like it.

## Supported versions

Only the latest release gets security fixes. MakerMon tells you when a newer release is out (Config → Updates).

## Scope

MakerMon talks to machines on your local network, so reports about the following are especially welcome:
- secrets (access codes, API keys, tokens, webhook URLs) leaking out of the system credential store, into logs or into files
- commands reaching a machine that the user didn't ask for, or getting past MakerMon's G-code safety checks
- the bundled FFmpeg: report problems in FFmpeg itself to the FFmpeg project as well. MakerMon updates its copy for FFmpeg security releases.
