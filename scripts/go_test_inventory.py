#!/usr/bin/env python3
"""Go -> Rust test-port inventory.

Walks every Go `*_test.go` in the reference repo, maps its package to the owning
Rust crate and reports which Go `TestXxx` functions have a Rust counterpart.

A Go test counts as ported when either:
  * a Rust source file contains the marker  `go: <path>_test.go::TestXxx`
    (any comment style; this is the convention for all new ports), or
  * a Rust `fn` inside the owning crate has the snake_case of the Go test name
    (`TestFooBar` -> `foo_bar`) as a substring (legacy ports, fuzzy).
A Go test (or file) listed in docs/waivers/*.json is excluded with its stated reason.

usage: go_test_inventory.py [--crate nr-db] [--files] [--json out.json] [--pending N]
"""
import argparse, collections, json, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
REF = os.path.abspath(os.path.join(ROOT, "..", "9router-go-ref"))

# longest prefix wins
CRATE_MAP = [
    ("internal/db", "nr-db"), ("internal/dbmigrate", "nr-db"), ("internal/dbtest", "nr-db"),
    ("internal/providers", "nr-providers"), ("internal/models", "nr-providers"),
    ("internal/translator", "nr-translator"), ("internal/thinking", "nr-translator"),
    ("internal/jsonfence", "nr-translator"), ("internal/fastjson", "nr-translator"),
    ("internal/tokensaver", "nr-tokensaver"), ("internal/headroom", "nr-tokensaver"),
    ("internal/errclass", "nr-resilience"), ("internal/resilience", "nr-resilience"),
    ("internal/modelbreaker", "nr-resilience"), ("internal/modelhealth", "nr-resilience"),
    ("internal/connlimit", "nr-resilience"), ("internal/healthz", "nr-resilience"),
    ("internal/headerquota", "nr-resilience"), ("internal/netguard", "nr-resilience"),
    ("internal/fetchgate", "nr-resilience"), ("internal/uptime", "nr-resilience"),
    ("internal/guardrails", "nr-policy"), ("internal/budget", "nr-policy"),
    ("internal/pricing", "nr-policy"), ("internal/promptcache", "nr-policy"),
    ("internal/semanticcache", "nr-policy"), ("internal/policy", "nr-policy"),
    ("internal/audit", "nr-policy"), ("internal/schedule", "nr-policy"),
    ("internal/proxy", "nr-executor"), ("internal/acp", "nr-executor"),
    ("internal/handlers/chat", "nr-chat"), ("internal/handlers/shared", "nr-chat"),
    ("internal/combos", "nr-chat"), ("internal/combopresets", "nr-chat"),
    ("internal/quota", "nr-chat"), ("internal/usagetracker", "nr-chat"),
    ("internal/codexquota", "nr-chat"), ("internal/codexplan", "nr-chat"),
    ("internal/detection", "nr-chat"),
    ("internal/auth", "nr-auth"), ("internal/middleware", "nr-auth"),
    ("internal/vault", "nr-auth"), ("internal/handlers/sso", "nr-auth"),
    ("internal/handlers/oauth", "nr-oauth"), ("internal/browserlogin", "nr-oauth"),
    ("internal/browsercookies", "nr-oauth"),
    ("internal/handlers/dashboard", "nr-api"), ("internal/handlers/media", "nr-api"),
    ("internal/handlers/batches", "nr-api"), ("internal/handlers/dto", "nr-api"),
    ("internal/handlerutil", "nr-api"), ("internal/clientconfig", "nr-api"),
    ("internal/assessment", "nr-api"), ("internal/analyticsrange", "nr-api"),
    ("internal/autoclawcheckin", "nr-api"), ("internal/minimaxcheckin", "nr-api"),
    ("internal/qodercheckin", "nr-api"), ("internal/customjson", "nr-api"),
    ("internal/webhook", "nr-api"), ("internal/keikey", "nr-api"),
    ("internal/handlers", "nr-server"), ("internal/integration", "nr-server"),
    ("internal/app", "nr-server"), ("internal/daemon", "nr-server"),
    ("internal/service", "nr-server"), ("internal/updater", "nr-server"),
    ("internal/shutdown", "nr-server"), ("internal/tray", "nr-server"),
    ("internal/tunnel", "nr-server"), ("internal/mitm", "nr-server"),
    ("internal/proc", "nr-server"), ("internal/log", "nr-core"),
    ("internal/config", "nr-core"), ("internal/constants", "nr-core"),
    ("internal/atomicfile", "nr-core"), ("internal/observ", "nr-core"),
    ("internal/tracing", "nr-core"), ("internal/changelogfrag", "nr-core"),
    ("internal/testnet", "nr-core"), ("internal/bench", "nr-core"),
    ("cmd", "nr-server"),
]


def crate_of(rel):
    best = None
    for pre, crate in CRATE_MAP:
        if rel.startswith(pre + "/") and (best is None or len(pre) > len(best[0])):
            best = (pre, crate)
    return best[1] if best else "nr-core"


def snake(name):
    s = re.sub(r"^Test", "", name)
    s = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", s)
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", s)
    return re.sub(r"_+", "_", s).lower().strip("_")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--crate")
    ap.add_argument("--files", action="store_true", help="per-file table")
    ap.add_argument("--json")
    ap.add_argument("--pending", type=int, default=0, help="print N pending files (largest first)")
    a = ap.parse_args()

    # docs/waivers/*.json: {"<rel>_test.go": "reason"} waives a file,
    # {"<rel>_test.go::TestX": "reason"} waives one test.
    waivers = {}
    wd = os.path.join(ROOT, "docs", "waivers")
    if os.path.isdir(wd):
        for wf in sorted(os.listdir(wd)):
            if wf.endswith(".json"):
                waivers.update(json.load(open(os.path.join(wd, wf))))

    # Rust side
    markers = set()
    fn_names = collections.defaultdict(set)  # crate -> {fn names}
    mrx = re.compile(r"go:\s*([\w/.\-]+_test\.go)::(Test\w+)")
    frx = re.compile(r"\bfn\s+(\w+)\s*\(")
    for dp, dn, fns in os.walk(os.path.join(ROOT, "crates")):
        if "/target" in dp:
            continue
        if "crates/" not in dp + "/":
            continue
        crate = (dp + "/").split("crates/")[1].split("/")[0]
        if not crate:
            continue
        for f in fns:
            if not f.endswith(".rs"):
                continue
            t = open(os.path.join(dp, f), errors="ignore").read()
            for m in mrx.finditer(t):
                markers.add((m.group(1), m.group(2)))
            for m in frx.finditer(t):
                fn_names[crate].add(m.group(1))

    files = []
    trx = re.compile(r"^func (Test\w+)\(", re.M)
    for dp, dn, fns in os.walk(REF):
        if any(p in dp for p in ("/node_modules", "/.git", "/web", "/site", "/wiki")):
            continue
        for f in fns:
            if not f.endswith("_test.go"):
                continue
            full = os.path.join(dp, f)
            rel = os.path.relpath(full, REF)
            names = trx.findall(open(full, errors="ignore").read())
            if not names:
                continue
            crate = crate_of(rel)
            if a.crate and crate != a.crate:
                continue
            done, pend = [], []
            for n in names:
                if f"{rel}::{n}" in waivers:
                    done.append(n)
                    continue
                sn = snake(n)
                hit = (rel, n) in markers or (
                    len(sn) >= 6 and any(sn in fn for fn in fn_names[crate]))
                (done if hit else pend).append(n)
            waived = rel in waivers
            files.append(dict(file=rel, crate=crate, total=len(names), done=len(done),
                              pending=pend, waived=waivers.get(rel)))

    tot = collections.defaultdict(lambda: [0, 0, 0])
    for r in files:
        t = tot[r["crate"]]
        if r["waived"]:
            t[2] += r["total"]
        else:
            t[0] += r["total"]
            t[1] += r["done"]
    print(f"{'crate':16} {'go tests':>9} {'ported':>8} {'pending':>8} {'waived':>7}")
    g = [0, 0, 0]
    for c in sorted(tot):
        t = tot[c]
        print(f"{c:16} {t[0]:9} {t[1]:8} {t[0]-t[1]:8} {t[2]:7}")
        g = [g[0] + t[0], g[1] + t[1], g[2] + t[2]]
    print(f"{'TOTAL':16} {g[0]:9} {g[1]:8} {g[0]-g[1]:8} {g[2]:7}")

    if a.files:
        for r in sorted(files, key=lambda r: (r["crate"], -(r["total"] - r["done"]))):
            if r["total"] - r["done"] and not r["waived"]:
                print(f"{r['crate']:14} {r['total']-r['done']:4}/{r['total']:<4} {r['file']}")
    if a.pending:
        pend = sorted((r for r in files if r["total"] - r["done"] and not r["waived"]),
                      key=lambda r: -(r["total"] - r["done"]))[: a.pending]
        for r in pend:
            print(r["crate"], r["file"], len(r["pending"]))
    if a.json:
        json.dump(files, open(a.json, "w"), indent=1)


main()
