#!/usr/bin/env python3
"""Auto-restore Rust sources that an agent truncated with a whole-file write.

Keeps a mirror of every crates/**/*.rs file. When a file shrinks to under 30% of
its mirrored size (and the mirror was >2 KB), it is restored from the mirror and
the event is logged; otherwise the mirror is refreshed. Mirror lags by one poll.

usage: scripts/clobber_guard.py [poll_seconds=5]
"""
import os, shutil, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MIRROR = "/tmp/rs-router-mirror"
poll = float(sys.argv[1]) if len(sys.argv) > 1 else 5.0


def sources():
    for base, dirs, files in os.walk(os.path.join(ROOT, "crates")):
        dirs[:] = [d for d in dirs if d != "target"]
        for f in files:
            if f.endswith(".rs"):
                yield os.path.join(base, f)


def main():
    while True:
        for path in sources():
            rel = os.path.relpath(path, ROOT)
            mirror = os.path.join(MIRROR, rel)
            try:
                size = os.path.getsize(path)
            except OSError:
                continue
            if os.path.exists(mirror):
                old = os.path.getsize(mirror)
                if old > 2048 and size < old * 0.3:
                    shutil.copy2(mirror, path)
                    print(f"{time.strftime('%H:%M:%S')} RESTORED {rel}: {size} -> {old} bytes", flush=True)
                    continue
                if os.path.getmtime(mirror) >= os.path.getmtime(path) and old == size:
                    continue
            os.makedirs(os.path.dirname(mirror), exist_ok=True)
            shutil.copy2(path, mirror)
        time.sleep(poll)


if __name__ == "__main__":
    main()
