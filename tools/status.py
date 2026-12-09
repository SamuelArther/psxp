#!/usr/bin/env python3
"""Keeps status.json up to date: the one place this emulator's status and test scores live.

The fROM0 website (https://samuelarther.github.io/fROM0/) reads status.json from GitHub, so
whenever a full test run changes a score, update it here IN THE SAME COMMIT.

    python tools/status.py show                         print it as a table
    python tools/status.py set "AccuracyCoin" 147 0     pass, fail (total = pass + fail + skip)
    python tools/status.py set "Test ROMs" 142 0 --skip 22 --note "22 proven skips"
    python tools/status.py set "Test ROMs" 142 0 --total 164   (give the total if it isn't pass+fail+skip)
    python tools/status.py remove "Old suite"
    python tools/status.py status beta                  beta | wip | planned
    python tools/status.py check                        is the file valid, does the version match?

Every change sets "updated" to today's date (written out as YYYY-MM-DD, never "today") and
copies the version from Cargo.toml / package.json. Only use numbers from a real, full run.
"""
import datetime, json, os, re, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PATH = os.path.join(ROOT, "status.json")
STATUSES = ("beta", "wip", "planned")
KEYS = ("name", "console", "status", "version", "updated", "suites")


def project_version():
    """The version in Cargo.toml (Rust) or package.json (Sprite0)."""
    cargo = os.path.join(ROOT, "Cargo.toml")
    if os.path.exists(cargo):
        package = open(cargo, encoding="utf-8").read().split("[package]", 1)[-1].split("\n[", 1)[0]
        m = re.search(r'^version\s*=\s*"([^"]+)"', package, re.M)
        return m.group(1) if m else None
    pkg = os.path.join(ROOT, "package.json")
    if os.path.exists(pkg):
        return json.load(open(pkg, encoding="utf-8")).get("version")
    return None


def load():
    return json.load(open(PATH, encoding="utf-8"))


def save(s):
    s["updated"] = datetime.date.today().isoformat()
    v = project_version()
    if v:
        s["version"] = v
    s = {k: s[k] for k in KEYS if k in s}
    with open(PATH, "w", encoding="utf-8", newline="\n") as f:
        json.dump(s, f, indent=2, ensure_ascii=False)
        f.write("\n")


def problems(s):
    out = [f"missing {k}" for k in KEYS if k not in s]
    if s.get("status") not in STATUSES:
        out.append(f"status must be one of {STATUSES}")
    if not re.fullmatch(r"0\.\d+\.\d+", str(s.get("version", ""))):
        out.append("version must be 0.x.y (nothing is 1.0 until it's completely done)")
    if project_version() and s.get("version") != project_version():
        out.append(f"version {s.get('version')} doesn't match the project's {project_version()}")
    if not re.fullmatch(r"\d{4}-\d\d-\d\d", str(s.get("updated", ""))):
        out.append("updated must be a date like 2026-12-09")
    for t in s.get("suites", []):
        for k in ("name", "pass", "fail", "skip", "total"):
            if k not in t:
                out.append(f"suite {t.get('name')}: missing {k}")
        if all(isinstance(t.get(k), int) for k in ("pass", "fail", "skip", "total")):
            if t["pass"] + t["fail"] + t["skip"] > t["total"]:
                out.append(f"suite {t['name']}: pass + fail + skip is more than total")
    return out


def show(s):
    print(f"{s['name']} ({s['console']}) {s['status']} {s['version']}, updated {s['updated']}")
    for t in s["suites"]:
        extra = f"  ({t['note']})" if t.get("note") else ""
        skip = f", {t['skip']} skipped" if t["skip"] else ""
        print(f"  {t['name']}: {t['pass']} / {t['total']} pass, {t['fail']} fail{skip}{extra}")


def main(a):
    if not a or a[0] in ("-h", "--help", "help"):
        print(__doc__)
        return 0
    s = load()
    cmd = a[0]
    if cmd == "show":
        show(s)
    elif cmd == "check":
        p = problems(s)
        for x in p:
            print("status.json:", x)
        if not p:
            print("status.json is fine")
        return 1 if p else 0
    elif cmd == "status":
        if len(a) < 2 or a[1] not in STATUSES:
            print("usage: status beta|wip|planned")
            return 2
        s["status"] = a[1]
        save(s)
    elif cmd == "set":
        if len(a) < 4:
            print('usage: set "Suite name" PASS FAIL [--skip N] [--total N] [--note TEXT]')
            return 2
        name, passed, failed = a[1], int(a[2]), int(a[3])
        opts = dict(zip(a[4::2], a[5::2]))
        skip = int(opts.get("--skip", 0))
        total = int(opts.get("--total", passed + failed + skip))
        suite = next((t for t in s["suites"] if t["name"] == name), None)
        if suite is None:
            suite = {"name": name}
            s["suites"].append(suite)
        note = opts.get("--note", suite.get("note", ""))
        suite.clear()
        suite.update(name=name, **{"pass": passed}, fail=failed, skip=skip, total=total, note=note)
        save(s)
        show(load())
    elif cmd == "remove":
        s["suites"] = [t for t in s["suites"] if t["name"] != a[1]]
        save(s)
    else:
        print("unknown command:", cmd)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
