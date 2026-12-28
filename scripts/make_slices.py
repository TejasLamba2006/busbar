#!/usr/bin/env python3
"""Split pending Go tests into agent-sized slices.

Reads the inventory JSON (scripts/go_test_inventory.py --json) and groups pending
tests per crate by Go package dir, then by file-name prefix for large packages,
packing groups into slices of roughly --target tests. Writes one file per slice to
docs/slices/<Name>.txt in the format:

    internal/<pkg>/<file>_test.go (<n> pending): TestA TestB ...

usage: make_slices.py [--inv /tmp/inv.json] [--target 200] [--out docs/slices]
"""
import argparse, collections, json, os, re

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

SHORT = {
    "busbar-api": "Api", "busbar-chat": "Chat", "busbar-executor": "Exec", "busbar-server": "Server",
    "busbar-providers": "Prov", "busbar-db": "Db", "busbar-oauth": "Oauth", "busbar-core": "Core",
    "busbar-tokensaver": "Tok", "busbar-translator": "Tr", "busbar-policy": "Pol",
    "busbar-resilience": "Res", "busbar-auth": "Auth",
}


def prefix(path):
    base = os.path.basename(path)[: -len("_test.go")]
    return re.split(r"[_.]", base)[0]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--inv", default="/tmp/inv.json")
    ap.add_argument("--target", type=int, default=200)
    ap.add_argument("--out", default=os.path.join(ROOT, "docs", "slices"))
    a = ap.parse_args()

    rows = [r for r in json.load(open(a.inv)) if r["pending"]]
    by_crate = collections.defaultdict(list)
    for r in rows:
        by_crate[r["crate"]].append(r)

    os.makedirs(a.out, exist_ok=True)
    for f in os.listdir(a.out):
        if f.endswith(".txt"):
            os.remove(os.path.join(a.out, f))

    summary = []
    for crate in sorted(by_crate):
        # group key: package dir; split oversized packages by file prefix
        groups = collections.defaultdict(list)
        for r in by_crate[crate]:
            groups[os.path.dirname(r["file"])].append(r)
        units = []
        for pkg, files in sorted(groups.items()):
            n = sum(len(r["pending"]) for r in files)
            if n <= a.target:
                units.append((pkg, files))
                continue
            sub = collections.defaultdict(list)
            for r in files:
                sub[prefix(r["file"])].append(r)
            for p, fs in sorted(sub.items()):
                units.append((f"{pkg}:{p}", fs))

        # pack units into slices
        slices, cur, cur_n = [], [], 0
        for key, fs in units:
            n = sum(len(r["pending"]) for r in fs)
            if cur and cur_n + n > a.target:
                slices.append(cur)
                cur, cur_n = [], 0
            cur.extend(fs)
            cur_n += n
        if cur:
            slices.append(cur)

        for i, fs in enumerate(slices, 1):
            name = f"{SHORT.get(crate, crate)}{i}"
            n = sum(len(r["pending"]) for r in fs)
            with open(os.path.join(a.out, f"{name}.txt"), "w") as out:
                out.write(f"# slice {name} crate={crate} pending={n} files={len(fs)}\n")
                for r in sorted(fs, key=lambda r: r["file"]):
                    out.write(f"{r['file']} ({len(r['pending'])} pending): {' '.join(r['pending'])}\n")
            summary.append((name, crate, n, len(fs)))

    for name, crate, n, nf in summary:
        print(f"{name:<10} {crate:<14} pending={n:>4} files={nf:>4}")
    print("total pending:", sum(s[2] for s in summary), "slices:", len(summary))


if __name__ == "__main__":
    main()
