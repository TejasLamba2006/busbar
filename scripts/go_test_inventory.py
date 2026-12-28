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

usage: go_test_inventory.py [--crate busbar-db] [--files] [--json out.json] [--pending N]
"""
import argparse, collections, json, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
REF = os.path.abspath(os.path.join(ROOT, "..", "9router-go-ref"))

# longest prefix wins
CRATE_MAP = [
    ("internal/db", "busbar-db"), ("internal/dbmigrate", "busbar-db"), ("internal/dbtest", "busbar-db"),
    ("internal/providers", "busbar-providers"), ("internal/models", "busbar-providers"),
    ("internal/translator", "busbar-translator"), ("internal/thinking", "busbar-translator"),
    ("internal/jsonfence", "busbar-translator"), ("internal/fastjson", "busbar-translator"),
    ("internal/tokensaver", "busbar-tokensaver"), ("internal/headroom", "busbar-tokensaver"),
    ("internal/errclass", "busbar-resilience"), ("internal/resilience", "busbar-resilience"),
    ("internal/modelbreaker", "busbar-resilience"), ("internal/modelhealth", "busbar-resilience"),
    ("internal/connlimit", "busbar-resilience"), ("internal/healthz", "busbar-resilience"),
    ("internal/headerquota", "busbar-resilience"), ("internal/netguard", "busbar-resilience"),
    ("internal/fetchgate", "busbar-resilience"), ("internal/uptime", "busbar-resilience"),
    ("internal/guardrails", "busbar-policy"), ("internal/budget", "busbar-policy"),
    ("internal/pricing", "busbar-policy"), ("internal/promptcache", "busbar-policy"),
    ("internal/semanticcache", "busbar-policy"), ("internal/policy", "busbar-policy"),
    ("internal/audit", "busbar-policy"), ("internal/schedule", "busbar-policy"),
    ("internal/proxy", "busbar-executor"), ("internal/acp", "busbar-executor"),
    ("internal/handlers/chat", "busbar-chat"), ("internal/handlers/shared", "busbar-chat"),
    ("internal/combos", "busbar-chat"), ("internal/combopresets", "busbar-chat"),
    ("internal/quota", "busbar-chat"), ("internal/usagetracker", "busbar-chat"),
    ("internal/codexquota", "busbar-chat"), ("internal/codexplan", "busbar-chat"),
    ("internal/detection", "busbar-chat"),
    ("internal/auth", "busbar-auth"), ("internal/middleware", "busbar-auth"),
    ("internal/vault", "busbar-auth"), ("internal/handlers/sso", "busbar-auth"),
    ("internal/handlers/oauth", "busbar-oauth"), ("internal/browserlogin", "busbar-oauth"),
    ("internal/browsercookies", "busbar-oauth"),
    ("internal/handlers/dashboard", "busbar-api"), ("internal/handlers/media", "busbar-api"),
    ("internal/handlers/batches", "busbar-api"), ("internal/handlers/dto", "busbar-api"),
    ("internal/handlerutil", "busbar-api"), ("internal/clientconfig", "busbar-api"),
    ("internal/assessment", "busbar-api"), ("internal/analyticsrange", "busbar-api"),
    ("internal/autoclawcheckin", "busbar-api"), ("internal/minimaxcheckin", "busbar-api"),
    ("internal/qodercheckin", "busbar-api"), ("internal/customjson", "busbar-api"),
    ("internal/webhook", "busbar-api"), ("internal/keikey", "busbar-api"),
    ("internal/handlers", "busbar-server"), ("internal/integration", "busbar-server"),
    ("internal/app", "busbar-server"), ("internal/daemon", "busbar-server"),
    ("internal/service", "busbar-server"), ("internal/updater", "busbar-server"),
    ("internal/shutdown", "busbar-server"), ("internal/tray", "busbar-server"),
    ("internal/tunnel", "busbar-server"), ("internal/mitm", "busbar-server"),
    ("internal/proc", "busbar-server"), ("internal/log", "busbar-core"),
    ("internal/config", "busbar-core"), ("internal/constants", "busbar-core"),
    ("internal/atomicfile", "busbar-core"), ("internal/observ", "busbar-core"),
    ("internal/tracing", "busbar-core"), ("internal/changelogfrag", "busbar-core"),
    ("internal/testnet", "busbar-core"), ("internal/bench", "busbar-core"),
    ("cmd", "busbar-server"),
]


def crate_of(rel):
    best = None
    for pre, crate in CRATE_MAP:
        if rel.startswith(pre + "/") and (best is None or len(pre) > len(best[0])):
            best = (pre, crate)
    return best[1] if best else "busbar-core"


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
