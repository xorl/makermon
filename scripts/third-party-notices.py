#!/usr/bin/env python3
"""Writes THIRD_PARTY_NOTICES.txt: every third-party component that ships inside MakerMon, with its
license and the license text it comes with.

    python scripts/third-party-notices.py

Run it after changing dependencies (Cargo.lock, package-lock.json) or the bundled ffmpeg.

- Rust: the crates compiled into the app for the platforms we release (macOS arm64, Windows x64), from
  `cargo metadata`. Build scripts, dev-dependencies and proc-macros (compile-time only) aren't in the app,
  so they're left out. License texts are read from each crate's own source package.
- JavaScript: the npm packages whose code ends up in the frontend bundle, found from a source-mapped
  `vite build`.
- FFmpeg: the bundled executable (scripts/ffmpeg.env), with scripts/licenses/LGPL-2.1.txt.
- Credits for work MakerMon builds on without bundling it: scripts/licenses/credits.txt (edit by hand).

    python scripts/third-party-notices.py --check

--check writes nothing (with --allow-stale, an out-of-date file is only a warning). It fails (exit 1) if the file is out of date, if a component's license isn't on the
ALLOWED list (licenses GPL-3.0-or-later code may include), or if a license text is missing. CI runs it.

A crate offering a choice (MIT OR Apache-2.0) is listed under the first license here it offers, in the
order of PREFER below. Identical license texts are printed once, with every component that uses them.
"""

import glob
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "THIRD_PARTY_NOTICES.txt")
TARGETS = ["aarch64-apple-darwin", "x86_64-pc-windows-msvc"]
PREFER = ["MIT", "Apache-2.0", "BSD-3-Clause", "BSD-2-Clause", "ISC", "Zlib", "Unlicense", "Unicode-3.0", "BSL-1.0", "MPL-2.0", "LGPL-2.1-or-later"]
# Licenses whose code may ship inside a GPL-3.0-or-later program. A new dependency under anything else fails
# --check: decide whether it's acceptable before adding it here.
ALLOWED = {
    "MIT", "MIT-0", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "ISC", "Zlib", "Unlicense", "CC0-1.0",
    "Unicode-3.0", "Unicode-DFS-2016", "BSL-1.0", "MPL-2.0", "LGPL-2.1-or-later", "LGPL-3.0-or-later",
    "GPL-3.0-or-later", "GPL-3.0-only", "GPL-2.0-or-later",
}
LICENSE_NAME = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense)([-._].*)?$", re.I)
CARGO = os.environ.get("CARGO", "cargo")
WIDTH = 78


def run(cmd, cwd=ROOT):
    return subprocess.run(cmd, cwd=cwd, check=True, capture_output=True, text=True, encoding="utf-8", shell=sys.platform == "win32" and cmd[0] == "npx").stdout


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read().replace("\r\n", "\n").strip("\n") + "\n"


def allowed(expr):
    """Whether an SPDX expression can be satisfied with ALLOWED licenses: any option of an OR, every part of
    an AND. Exceptions (WITH LLVM-exception) only add permissions, so the base license decides."""
    tokens = re.findall(r"\(|\)|[^\s()/]+", (expr or "").replace("/", " OR "))
    pos = 0

    def peek():
        return tokens[pos] if pos < len(tokens) else None

    def factor():
        nonlocal pos
        tok = peek()
        if tok is None or tok in ("AND", "OR", "WITH", ")"):
            return False
        pos += 1
        if tok == "(":
            ok = either()
            if peek() != ")":
                return False
            pos += 1
        else:
            ok = tok in ALLOWED
        if peek() == "WITH":
            pos += 2
        return ok

    def both():
        nonlocal pos
        ok = factor()
        while peek() == "AND":
            pos += 1
            ok = factor() and ok
        return ok

    def either():
        nonlocal pos
        ok = both()
        while peek() == "OR":
            pos += 1
            ok = both() or ok
        return ok

    ok = bool(tokens) and either()
    return ok and pos == len(tokens)


# ---------- Rust ----------

def rust_packages():
    """Crates linked into the app for any release target: {id: package}."""
    keep = {}
    for target in TARGETS:
        meta = json.loads(run([CARGO, "metadata", "--format-version", "1", "--locked", "--filter-platform", target], cwd=os.path.join(ROOT, "src-tauri")))
        pkgs = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        root = meta["resolve"]["root"]
        todo, seen = [root], {root}
        while todo:
            for dep in nodes[todo.pop()]["deps"]:
                if not any(k["kind"] is None for k in dep["dep_kinds"]) or dep["pkg"] in seen:
                    continue  # build-dependency or dev-dependency only
                p = pkgs[dep["pkg"]]
                libs = [t for t in p["targets"] if not set(t["kind"]) & {"test", "bench", "example", "bin", "custom-build"}]
                if libs and all("proc-macro" in t["kind"] for t in libs):
                    continue  # runs inside the compiler, not part of the app
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
        keep.update({i: pkgs[i] for i in seen if i != root})
    return keep.values()


def choose(expr):
    """The licenses that apply: one of an OR choice, all of an AND (or anything with parentheses)."""
    expr = (expr or "").strip()
    if not expr:
        return []
    if "AND" in expr or "(" in expr or "WITH" in expr:
        return [expr]
    options = [o.strip() for o in re.split(r"\s+OR\s+|/", expr)]
    return [min(options, key=lambda o: PREFER.index(o) if o in PREFER else len(PREFER))]


def license_files(folder, wanted, declared_file=None):
    """The crate's license files for the chosen license (and NOTICE files, which Apache-2.0 requires kept)."""
    if declared_file:
        return [os.path.join(folder, declared_file)]
    names = sorted(n for n in os.listdir(folder) if LICENSE_NAME.match(n) and os.path.isfile(os.path.join(folder, n)))
    notices = [n for n in names if n.lower().startswith("notice")]
    names = [n for n in names if n not in notices]
    tags = {"MIT": ["mit"], "Apache-2.0": ["apache"], "BSD-3-Clause": ["bsd"], "BSD-2-Clause": ["bsd"], "Zlib": ["zlib"], "ISC": ["isc"], "Unlicense": ["unlicense"], "MPL-2.0": ["mpl"], "BSL-1.0": ["boost", "bsl"]}
    picked = names
    if len(names) > 1 and wanted in tags:
        match = [n for n in names if any(t in n.lower() for t in tags[wanted])]
        picked = match or [n for n in names if not any(t in n.lower() for ts in tags.values() for t in ts)] or names
    return [os.path.join(folder, n) for n in picked + notices]


# ---------- JavaScript ----------

def npm_packages():
    """npm packages with code in the built frontend, found through source maps."""
    run(["npx", "vite", "build", "--sourcemap"])
    names = set()
    for m in glob.glob(os.path.join(ROOT, "build", "**", "*.map"), recursive=True):
        for src in json.load(open(m, encoding="utf-8")).get("sources", []):
            hit = re.search(r"node_modules/((?:@[^/]+/)?[^/]+)", src.replace("\\", "/"))
            if hit:
                names.add(hit.group(1))
    run(["npx", "vite", "build"])  # leave the normal build (no source maps) in place
    out = []
    for name in sorted(names):
        folder = os.path.join(ROOT, "node_modules", *name.split("/"))
        pj = json.load(open(os.path.join(folder, "package.json"), encoding="utf-8"))
        repo = pj.get("repository")
        repo = repo.get("url") if isinstance(repo, dict) else repo
        out.append({"name": name, "version": pj["version"], "license": pj.get("license", ""), "repo": (repo or "").removeprefix("git+"), "folder": folder})
    return out


# ---------- output ----------

def main(check=False, allow_stale=False):
    components = []  # [label, license used, source, [license texts], kind, declared license expression]
    fallback = {}  # SPDX id -> a standard text, for packages that ship none
    missing = []

    for p in sorted(rust_packages(), key=lambda p: (p["name"], p["version"])):
        folder = os.path.dirname(p["manifest_path"])
        lic = choose(p.get("license"))
        files = license_files(folder, lic[0] if lic else "", p.get("license_file"))
        texts = [read(f) for f in files]
        if len(lic) == 1 and len(files) == 1 and lic[0] in PREFER:
            fallback.setdefault(lic[0], texts[0])
        components.append([f"{p['name']} {p['version']}", " / ".join(lic) or p.get("license") or "unknown", p.get("repository") or f"https://crates.io/crates/{p['name']}", texts, "Rust crate", p.get("license") or ""])

    for p in npm_packages():
        files = license_files(p["folder"], p["license"])
        texts = [read(f) for f in files]
        components.append([f"{p['name']} {p['version']}", p["license"], p["repo"] or f"https://www.npmjs.com/package/{p['name']}", texts, "npm package", p["license"]])

    for c in components:
        if not c[3]:
            if c[1] in fallback:
                c[3] = [f"(This package doesn't include a license file; the {c[1]} text it is licensed under:)\n\n" + fallback[c[1]]]
            else:
                missing.append(c[0])

    ffmpeg = dict(re.findall(r"^(\w+)=(.*)$", read(os.path.join(ROOT, "scripts", "ffmpeg.env")), re.M))
    lgpl = read(os.path.join(ROOT, "scripts", "licenses", "LGPL-2.1.txt"))
    credits = read(os.path.join(ROOT, "scripts", "licenses", "credits.txt"))

    # Group identical texts.
    groups = {}
    for c in components:
        key = "\n\n".join(c[3]) if c[3] else ""
        groups.setdefault(key, []).append(c)

    bar = "=" * WIDTH
    rule = "-" * WIDTH
    out = [
        "MakerMon third-party notices",
        bar,
        "",
        "MakerMon is free software under the GNU General Public License v3.0 or",
        "later (see LICENSE). The installers also contain the third-party software",
        "listed below, each under its own license. Those licenses all allow it to be",
        "distributed as part of MakerMon; where a component offers a choice of",
        "licenses, the one used here is named.",
        "",
        "Contents: 1. FFmpeg  2. Credits  3. Components ("
        f"{sum(1 for c in components if c[4] == 'Rust crate')} Rust crates, "
        f"{sum(1 for c in components if c[4] == 'npm package')} JavaScript packages)  4. License texts",
        "",
        "Generated by scripts/third-party-notices.py from src-tauri/Cargo.lock and",
        "package-lock.json. Report anything missing or wrong as a GitHub issue.",
        "",
        bar,
        "1. FFmpeg",
        bar,
        "",
        f"FFmpeg {ffmpeg.get('FFMPEG_VERSION', '?')}, https://ffmpeg.org/",
        "Copyright (c) 2000-2026 the FFmpeg developers.",
        "License: GNU Lesser General Public License v2.1 or later (LGPL-2.1-or-later).",
        "",
        "MakerMon includes an unmodified FFmpeg executable (ffmpeg / ffmpeg.exe, next",
        "to the MakerMon program) to decode camera streams. MakerMon runs it as a",
        "separate program and does not link to it. It is built without GPL or",
        "non-free components, from the official source release:",
        f"  https://ffmpeg.org/releases/ffmpeg-{ffmpeg.get('FFMPEG_VERSION', '')}.tar.xz",
        f"  SHA-256 {ffmpeg.get('FFMPEG_SHA256', '')}",
        "The exact build options are in scripts/build-ffmpeg.sh in MakerMon's source.",
        "You may replace the executable with your own build of FFmpeg.",
        "",
        rule,
        lgpl.rstrip("\n"),
        "",
        bar,
        "2. Credits (work MakerMon builds on, not bundled code)",
        bar,
        "",
        credits.rstrip(chr(10)),
        "",
        bar,
        "3. Components",
        bar,
        "",
        "name version | license used | source | license text (section 4)",
        "",
    ]
    order = sorted(groups.items(), key=lambda g: (-len(g[1]), g[1][0][1], g[1][0][0]))
    number = {id(c): i + 1 for i, (_, cs) in enumerate(order) for c in cs}
    for c in sorted(components, key=lambda c: (c[4] != "npm package", c[0].lower())):
        out.append(f"{c[0]} ({c[4]}) | {c[1]} | {c[2]} | [{number[id(c)]}]")
    out += ["", bar, "4. License texts", bar]
    for i, (text, cs) in enumerate(order, 1):
        out += ["", rule, f"[{i}] {cs[0][1]}, used by:"]
        names = ", ".join(c[0] for c in sorted(cs, key=lambda c: c[0].lower()))
        line = ""
        for word in names.split(" "):
            if len(line) + len(word) + 1 > WIDTH:
                out.append(line)
                line = word
            else:
                line = f"{line} {word}".strip()
        out += [line, rule, ""]
        out.append(text.rstrip("\n") if text else "(no license text found; see the source link)")
    out.append("")

    text = "\n".join(out)
    if not check:
        with open(OUT, "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
        print(f"wrote {os.path.relpath(OUT, ROOT)}: {len(components)} components, {len(groups)} distinct license texts")
        if missing:
            print("no license text found for:", ", ".join(missing), file=sys.stderr)
        return 0
    problems = [f"{c[0]} ({c[4]}): license {c[5] or 'not declared'} is not on the allowed list" for c in components if not allowed(c[5])]
    problems += [f"{m}: no license text found" for m in missing]
    current = read(OUT) if os.path.exists(OUT) else ""
    if current.rstrip("\n") != text.rstrip("\n"):
        stale = "THIRD_PARTY_NOTICES.txt is out of date: run python scripts/third-party-notices.py and commit it"
        if allow_stale:  # Dependabot can't regenerate it; the weekly deps workflow will
            print(f"::warning::{stale}" if os.environ.get("GITHUB_ACTIONS") else f"warning: {stale}", file=sys.stderr)
        else:
            problems.append(stale)
    for p in problems:
        print(f"::error::{p}" if os.environ.get("GITHUB_ACTIONS") else f"error: {p}", file=sys.stderr)
    if not problems:
        print(f"ok: {len(components)} components, all licenses allowed, notices up to date")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(check="--check" in sys.argv[1:], allow_stale="--allow-stale" in sys.argv[1:]))
