#!/usr/bin/env python3
"""Tests a copy of the working tree while others edit it: builds every test target that compiles, runs those, lists the rest.

usage: scripts/partial_test.py OUTDIR [CRATE...]     (writes OUTDIR/{summary.txt,raw.txt,build.txt})
"""
import json, os, re, shutil, subprocess, sys, fcntl

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
out = os.path.abspath(sys.argv[1])
crates = sys.argv[2:]
os.makedirs(out, exist_ok=True)
lock = open(f"{root}/.tmp/snap.lock", "w")
fcntl.flock(lock, fcntl.LOCK_EX)
snap, tmp = f"{root}/.tmp/snapb", "/var/tmp/rs-router-snap"
shutil.rmtree(tmp, ignore_errors=True)  # killed tests leave their databases behind
os.makedirs(f"{tmp}/data", exist_ok=True)
subprocess.run(["rsync", "-a", "--delete", "--exclude=/target*", "--exclude=/.tmp", "--exclude=/.git", "--exclude=/graft",
                "--exclude=node_modules", f"{root}/", f"{snap}/"], check=True)
env = dict(os.environ, CARGO_TARGET_DIR=f"{root}/target-snap", TMPDIR=tmp, DATA_DIR=f"{tmp}/data",
           CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0", CARGO_INCREMENTAL="0")  # with debug data the build filled the disk
scope = [a for c in crates for a in ("-p", c)] or ["--workspace"]
build = subprocess.run(["cargo", "build", "--tests", "--keep-going", "--message-format", "json", *scope],
                       cwd=snap, env=env, capture_output=True, text=True)
exes, broken = [], {}
for line in build.stdout.splitlines():
    message = json.loads(line)
    if message.get("reason") == "compiler-artifact" and message.get("executable") and message["profile"]["test"]:
        exes.append((os.path.dirname(message["manifest_path"]), message["target"]["name"], message["executable"]))
    inner = message.get("message") or {}
    if inner.get("level") == "error" and message.get("target"):
        broken.setdefault(f'{message["manifest_path"].split("/")[-2]}:{message["target"]["name"]}', inner["message"])
open(f"{out}/build.txt", "w").write(build.stderr)
passed, failed, names, dead = 0, 0, [], []
with open(f"{out}/raw.txt", "w") as raw:
    for cwd, name, exe in exes:
        label = f"{os.path.basename(cwd)}:{name}"
        try:
            run = subprocess.run([exe], cwd=cwd, env=dict(env, CARGO_MANIFEST_DIR=cwd), capture_output=True, text=True,
                                 errors="replace", timeout=900)
            text = run.stdout + run.stderr
        except subprocess.TimeoutExpired as stuck:
            text = (stuck.stdout or b"").decode(errors="replace")
            dead.append(f"{label} timed out")
        raw.write(f"\n===== {label}\n{text}")
        raw.flush()
        result = re.findall(r"^test result: .*? (\d+) passed; (\d+) failed", text, re.M)
        if not result:
            dead.append(f"{label} ended without a result")
        passed += sum(int(p) for p, _ in result)
        failed += sum(int(f) for _, f in result)
        names += [f"{label} {t}" for t in sorted(set(re.findall(r"^test (.+?) \.\.\. FAILED$", text, re.M)))]
with open(f"{out}/summary.txt", "w") as fh:
    print(f"passed={passed} failed={failed} targets={len(exes)} not_compiling={len(broken)} dead={len(dead)}", file=fh)
    for title, rows in (("FAILED", names), ("DEAD", dead), ("NOT COMPILING", [f"{k} {v}" for k, v in sorted(broken.items())])):
        print(f"\n== {title}", *rows, sep="\n", file=fh)
print(open(f"{out}/summary.txt").readline())
