#!/bin/sh
# Cargo runner (macOS only, see .cargo/config.toml). Every rebuild gets a fresh ad-hoc signature, so
# Keychain treats it as a new app and asks again. Re-signing with one stable self-signed identity
# keeps "Always Allow" valid across rebuilds. One-time setup is in the README.
IDENTITY="${MAKERMON_SIGN_IDENTITY:-segv.net Maker Builder}"
if security find-identity -p codesigning 2>/dev/null | grep -q "\"$IDENTITY\""; then
  codesign --force --sign "$IDENTITY" --identifier com.makermon.app "$1" 2>/dev/null \
    || echo "dev-sign: codesign failed; Keychain may prompt" >&2
else
  echo "dev-sign: no \"$IDENTITY\" signing identity; Keychain will prompt each build (see README)" >&2
fi
exec "$@"
