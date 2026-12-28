#!/usr/bin/env python3
"""Deletes build outputs of workspace crates that no build touched for HOURS (default 4); cargo rebuilds them on demand."""
import os, shutil, sys, time

hours = float(sys.argv[1]) if len(sys.argv) > 1 else 4
now, freed = time.time(), 0
for target in ("target", "target-snap", "target-b"):
    base = f"{target}/debug/build"
    for crate in os.listdir(base) if os.path.isdir(base) else []:
        if not crate.startswith("busbar-"):
            continue
        for unit in os.listdir(f"{base}/{crate}"):
            path = f"{base}/{crate}/{unit}"
            stats = [os.lstat(os.path.join(d, f)) for d, _, fs in os.walk(path) for f in fs]
            if stats and now - max(max(s.st_mtime, s.st_atime) for s in stats) > hours * 3600:
                freed += sum(s.st_blocks * 512 for s in stats)
                shutil.rmtree(path, ignore_errors=True)
print(f"freed {freed / 1e9:.1f} GB")
