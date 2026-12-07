#!/usr/bin/env python3
"""Markdown report for the dependency-update pull request (.github/workflows/deps.yml): what changed in the
lockfiles since HEAD, license changes from THIRD_PARTY_NOTICES.txt, and the results of the checks.

    python scripts/deps-report.py > report.md

Check results come from the environment (set by the workflow): TESTS, NOTICES (success / failure / skipped)
and the log files CARGO_AUDIT_LOG, NPM_AUDIT_LOG, CHECK_LOG.
"""

import json
import os
import re
import subprocess

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def at_head(path):
    try:
        return subprocess.run(["git", "show", f"HEAD:{path}"], cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8").stdout
    except subprocess.CalledProcessError:
        return ""


def now(path):
    p = os.path.join(ROOT, path)
    return open(p, encoding="utf-8").read() if os.path.exists(p) else ""


def cargo_versions(lock):
    out = {}
    for name, version in re.findall(r'\[\[package\]\]\nname = "([^"]+)"\nversion = "([^"]+)"', lock.replace("\r\n", "\n")):
        out.setdefault(name, set()).add(version)
    return {k: ", ".join(sorted(v)) for k, v in out.items()}


def npm_versions(lock):
    if not lock:
        return {}
    pkgs = json.loads(lock).get("packages", {})
    return {k.split("node_modules/")[-1]: v.get("version", "") for k, v in pkgs.items() if k.startswith("node_modules/")}


def changes(old, new):
    rows = []
    for name in sorted(set(old) | set(new), key=str.lower):
        a, b = old.get(name), new.get(name)
        if a != b:
            rows.append((name, a or "(new)", b or "(removed)"))
    return rows


def notice_components(text):
    """name -> (version, license) from section 3 of THIRD_PARTY_NOTICES.txt."""
    out = {}
    for line in text.splitlines():
        m = re.match(r"^(\S+) (\S+) \((Rust crate|npm package)\) \| (.+?) \| ", line)
        if m:
            out[m.group(1)] = (m.group(2), m.group(4))
    return out


def table(rows, head=("package", "from", "to")):
    lines = [f"| {' | '.join(head)} |", f"|{'---|' * len(head)}"]
    lines += [f"| `{r[0]}` | {' | '.join(r[1:])} |" for r in rows]
    return "\n".join(lines)


def log(env):
    path = os.environ.get(env, "")
    if not path or not os.path.exists(path):
        return "(not run)"
    text = open(path, encoding="utf-8", errors="replace").read().strip()
    return text[-6000:] or "(no output)"


def mark(outcome):
    return {"success": "passed", "failure": "**failed**", "skipped": "skipped"}.get(outcome or "", outcome or "not run")


def main():
    cargo = changes(cargo_versions(at_head("src-tauri/Cargo.lock")), cargo_versions(now("src-tauri/Cargo.lock")))
    npm_all = changes(npm_versions(at_head("package-lock.json")), npm_versions(now("package-lock.json")))
    direct = set()
    pj = json.loads(now("package.json") or "{}")
    for key in ("dependencies", "devDependencies"):
        direct |= set(pj.get(key, {}))
    npm_direct = [r for r in npm_all if r[0] in direct]

    old_n, new_n = notice_components(at_head("THIRD_PARTY_NOTICES.txt")), notice_components(now("THIRD_PARTY_NOTICES.txt"))
    lic = []
    for name in sorted(set(old_n) | set(new_n), key=str.lower):
        a, b = old_n.get(name), new_n.get(name)
        if a and b and a[1] != b[1]:
            lic.append((name, f"{a[1]} ({a[0]})", f"{b[1]} ({b[0]})"))
        elif b and not a:
            lic.append((name, "(not shipped before)", f"{b[1]} ({b[0]})"))
        elif a and not b:
            lic.append((name, f"{a[1]} ({a[0]})", "(no longer shipped)"))

    out = [
        "Automated update of Rust and npm dependencies, within the version ranges in `Cargo.toml` and `package.json` "
        "(no major-version upgrades). Made by the **deps** workflow.",
        "",
        "## Checks",
        "",
        f"- Tests (`npm run check`, `cargo test`): {mark(os.environ.get('TESTS'))}",
        f"- Licenses and notices (`scripts/third-party-notices.py --check`): {mark(os.environ.get('NOTICES'))}",
        "- Security audits: see below (information only).",
        "",
        "Pull requests opened by a workflow don't start other workflows, so these results come from the update run itself.",
        "",
        "## Licenses of shipped components",
        "",
        f"THIRD_PARTY_NOTICES.txt is new: {len(new_n)} components listed." if not old_n
        else table(lic, ("component", "before", "after")) if lic
        else "No license changes, and no components added or removed from the app.",
        "",
        f"## Rust crates ({len(cargo)} changed)",
        "",
    ]
    if cargo:
        out += ["<details><summary>show</summary>", "", table(cargo), "", "</details>"]
    else:
        out.append("No changes.")
    out += ["", f"## npm packages ({len(npm_all)} changed, {len(npm_direct)} direct)", ""]
    if npm_direct:
        out += [table(npm_direct), ""]
    others = [r for r in npm_all if r[0] not in direct]
    if others:
        out += [f"<details><summary>{len(others)} indirect</summary>", "", table(others), "", "</details>"]
    if not npm_all:
        out.append("No changes.")
    for title, env in (("License check output", "CHECK_LOG"), ("cargo audit", "CARGO_AUDIT_LOG"), ("npm audit", "NPM_AUDIT_LOG")):
        out += ["", f"<details><summary>{title}</summary>", "", "```", log(env), "```", "", "</details>"]
    print("\n".join(out))


if __name__ == "__main__":
    main()
