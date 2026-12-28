#!/usr/bin/env python3
"""List non-test functions that only tests mention: ported code no production path calls.

rustc's dead_code lint cannot see these, because a `pub fn` in a library crate counts as used.
Matching is by name, so a function sharing its name with a used one is missed (never the reverse).

usage: scripts/unwired_functions.py [--crate busbar-chat]
"""
import argparse
import collections
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parent.parent / "crates"
FN = re.compile(r"^\s*pub(?:\([^)]*\))?\s+(?:const\s+|async\s+|unsafe\s+)*fn\s+([a-z_][a-z0-9_]*)", re.M)
WORD = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
TEST_MOD = re.compile(r"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*([;{])")
NOISE = re.compile(r'//[^\n]*|r#".*?"#|"(?:\\.|[^"\\])*"', re.S)


def is_test_file(path, test_modules):
    parts = path.relative_to(ROOT).parts
    if "tests" in parts or "benches" in parts:
        return True
    stem = path.stem
    if re.search(r"(^|_)tests?($|_)", stem) or any("go_test" in p or "go_ports" in p for p in parts):
        return True
    return any(path == m or m.with_suffix("") in path.parents for m in test_modules)


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--crate")
    args = args.parse_args()

    files = {p: p.read_text(errors="replace") for p in ROOT.glob("*/**/*.rs") if "target" not in p.parts}
    test_modules = set()
    for path, text in files.items():
        base = path.parent if path.stem in ("mod", "lib", "main") else path.with_suffix("")
        for name, kind in TEST_MOD.findall(text):
            if kind == ";":
                test_modules.add(base / f"{name}.rs")
                test_modules.add(base / name / "mod.rs")

    uses, defined = collections.Counter(), {}
    test_uses = collections.Counter()
    for path, text in files.items():
        inline = next((m for m in TEST_MOD.finditer(text) if m.group(2) == "{"), None)
        whole = is_test_file(path, test_modules)
        prod = "" if whole else text[: inline.start()] if inline else text
        test = text if whole else text[inline.start():] if inline else ""
        test_uses.update(WORD.findall(NOISE.sub(" ", test)))
        clean = NOISE.sub(" ", prod)
        uses.update(WORD.findall(clean))
        for match in FN.finditer(clean):
            defined.setdefault(match.group(1), []).append(path.relative_to(ROOT))

    total = 0
    for name, where in sorted(defined.items(), key=lambda kv: (str(kv[1][0]), kv[0])):
        if uses[name] > len(where) or name == "main":
            continue
        if args.crate and where[0].parts[0] != args.crate:
            continue
        total += 1
        print(f"{where[0]} {name} {'tests-only' if test_uses[name] else 'unused'}")
    print(f"{total} functions no production code mentions")


if __name__ == "__main__":
    main()
