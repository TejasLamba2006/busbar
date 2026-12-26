#!/usr/bin/env python3
"""Compare upstream 9Router (Node), 9router-go and rs-router on one machine.

Each router runs alone (the others are stopped) against its own copy of the
same seeded SQLite DB, behind the same mock upstream (bench/src/mock_upstream.rs,
a port of 9router-go benchmark/mock_upstream.go: 5 ms latency).

Measured per router:
  * install footprint on disk, startup time to first 200, idle memory
    (RSS and PSS summed over the whole process tree) at +5 s and +30 s;
  * per load phase (non-stream / stream chat, several concurrencies):
    throughput, latency percentiles, errors, peak tree RSS, CPU-ms per request;
  * memory after load settles;
  * proof of work: the reply text before the load, and the usage rows written for it.

The routers take turns for --rounds rounds, so drift on the machine hits all of them alike. The
report keeps every round and adds the median and the range per number.

usage: bench/compare.py [--routers node,go,rs] [--rounds 5] [--out docs/BENCHMARK.json] [--quick]
"""
import argparse, json, os, shutil, signal, sqlite3, statistics, subprocess, sys, threading, time, urllib.request

import psutil

HOME = os.path.expanduser("~")
BENCH = os.path.join(HOME, "nr-bench")
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LOADGEN = os.path.join(REPO, "bench", "target", "release", "loadgen")
SEED = os.path.join(BENCH, "seed", "data.sqlite")
API_KEY = "sk-benchmark-test-key"
CHAT = '{"model":"mock/mock-model","messages":[{"role":"user","content":"Hello"}],"stream":%s,"max_tokens":10}'

NODE_HOME = os.path.join(BENCH, "node-home")
NODE_PKG = os.path.join(BENCH, "node", "node_modules", "9router")

ROUTERS = {
    "node": {
        "label": "9Router (Node/Next.js) v0.6.3",
        "port": 20128,
        # What cli.js starts, without cli.js: the CLI kills every next-server process on the machine.
        # Leaves the CLI parent out of the memory numbers, in Node's favour.
        "cmd": ["node", "--max-old-space-size=6144", "custom-server.js"],
        "cwd": os.path.join(NODE_PKG, "app"),
        "env": {"HOME": NODE_HOME, "PORT": "20128", "HOSTNAME": "127.0.0.1", "NODE_ENV": "production",
                "NODE_PATH": os.path.join(NODE_HOME, ".9router", "runtime", "node_modules")},
        "db": os.path.join(NODE_HOME, ".9router", "db"),
        "ready": "/api/health",
        "chat": "/v1/chat/completions",
        "footprint": [os.path.join(BENCH, "node", "node_modules"), os.path.join(NODE_HOME, ".9router", "runtime")],
    },
    "go": {
        "label": "9router-go v1.9.20-exp.6",
        "port": 20141,
        "cmd": [os.path.join(BENCH, "go", "9router-go-linux-amd64")],
        "cwd": BENCH,
        "env": {"HOST": "127.0.0.1", "PORT": "20141", "DATA_DIR": os.path.join(BENCH, "run", "go")},
        "db": os.path.join(BENCH, "run", "go", "db"),
        "ready": "/health",
        "chat": "/v1/chat/completions",
        "footprint": [os.path.join(BENCH, "go", "9router-go-linux-amd64")],
    },
    "rs": {
        "label": "rs-router (Rust)",
        "port": 20140,
        "cmd": [os.path.join(BENCH, "rs", "rs-router"), "serve"],
        "cwd": BENCH,
        "env": {"HOST": "127.0.0.1", "PORT": "20140", "DATA_DIR": os.path.join(BENCH, "run", "rs")},
        "db": os.path.join(BENCH, "run", "rs", "db"),
        "ready": "/health",
        "chat": "/v1/chat/completions",
        "footprint": [os.path.join(BENCH, "rs", "rs-router")],
    },
}


def du(path):
    if os.path.isfile(path):
        return os.path.getsize(path)
    total = 0
    for root, _, files in os.walk(path):
        for f in files:
            fp = os.path.join(root, f)
            if not os.path.islink(fp):
                total += os.path.getsize(fp)
    return total


def tree(pid):
    try:
        p = psutil.Process(pid)
        return [p] + p.children(recursive=True)
    except psutil.NoSuchProcess:
        return []


def rss(pid):
    total = 0
    for p in tree(pid):
        try:
            total += p.memory_info().rss
        except psutil.NoSuchProcess:
            pass
    return total


def pss(pid):
    total = 0
    for p in tree(pid):
        try:
            total += p.memory_full_info().pss
        except psutil.NoSuchProcess:
            pass
    return total


def cpu_seconds(pid):
    total = 0.0
    for p in tree(pid):
        try:
            t = p.cpu_times()
            total += t.user + t.system
        except psutil.NoSuchProcess:
            pass
    return total


def http_ok(url, timeout=2):
    try:
        with urllib.request.urlopen(url, timeout=timeout) as r:
            return 200 <= r.status < 300
    except Exception:
        return False


def reset_db(cfg):
    shutil.rmtree(cfg["db"], ignore_errors=True)
    os.makedirs(cfg["db"])
    shutil.copy(SEED, os.path.join(cfg["db"], "data.sqlite"))


def start(name, cfg):
    reset_db(cfg)
    env = dict(os.environ, **cfg["env"])
    t0 = time.monotonic()
    proc = subprocess.Popen(cfg["cmd"], cwd=cfg["cwd"], env=env, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, start_new_session=True)
    url = f"http://127.0.0.1:{cfg['port']}{cfg['ready']}"
    while not http_ok(url, 1):
        if proc.poll() is not None:
            raise RuntimeError(f"{name} exited during startup ({proc.returncode})")
        if time.monotonic() - t0 > 180:
            raise RuntimeError(f"{name} not ready after 180 s")
        time.sleep(0.02)
    return proc, time.monotonic() - t0


def stop(proc):
    try:
        os.killpg(proc.pid, signal.SIGTERM)
        proc.wait(timeout=15)
    except Exception:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass


def loadgen(url, body, c, n):
    out = subprocess.run([LOADGEN, "--url", url, "--body", body, "--api-key", API_KEY,
                          "-c", str(c), "-n", str(n)], capture_output=True, text=True, check=True)
    return json.loads(out.stdout)


def phase(pid, url, body, c, n):
    peak, stop_evt = [0], threading.Event()

    def sample():
        while not stop_evt.is_set():
            peak[0] = max(peak[0], rss(pid))
            time.sleep(0.05)

    sampler = threading.Thread(target=sample)
    cpu0 = cpu_seconds(pid)
    sampler.start()
    result = loadgen(url, body, c, n)
    stop_evt.set()
    sampler.join()
    cpu = cpu_seconds(pid) - cpu0
    ok = max(result["requests"] - result["errors"], 1)
    result.update(concurrency=c, peak_rss_mb=peak[0] / 2**20, cpu_s=cpu, cpu_ms_per_req=cpu * 1e3 / ok)
    return result


def reply_text(url):
    request = urllib.request.Request(url, data=(CHAT % "false").encode(), headers={
        "content-type": "application/json", "authorization": f"Bearer {API_KEY}"})
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)["choices"][0]["message"]["content"]

def usage_rows(cfg):
    db = sqlite3.connect(os.path.join(cfg["db"], "data.sqlite"))
    return db.execute("select count(*) from usageHistory").fetchone()[0]

def bench_router(name, cfg, levels, quick):
    proc, startup = start(name, cfg)
    pid = proc.pid
    res = {"label": cfg["label"], "startup_s": startup,
           "footprint_mb": sum(du(p) for p in cfg["footprint"] if os.path.exists(p)) / 2**20}
    try:
        time.sleep(5)
        res["idle5_rss_mb"], res["idle5_pss_mb"] = rss(pid) / 2**20, pss(pid) / 2**20
        time.sleep(5 if quick else 25)
        res["idle30_rss_mb"], res["idle30_pss_mb"] = rss(pid) / 2**20, pss(pid) / 2**20
        url = f"http://127.0.0.1:{cfg['port']}{cfg['chat']}"
        if (text := reply_text(url)) != "Hello world":
            raise RuntimeError(f"{name} answered {text!r}")
        loadgen(url, CHAT % "false", 10, 200)  # warm-up (JIT, pools, caches)
        res["phases"] = []
        for stream in ("false", "true"):
            for c in levels:
                n = max(500 if quick else 3000, c * (20 if quick else 60))
                r = phase(pid, url, CHAT % stream, c, n)
                r["stream"] = stream == "true"
                res["phases"].append(r)
                print(f"  {name} stream={stream} c={c}: {r['rps']:.0f} rps p50={r['p50_ms']:.1f}ms "
                      f"p99={r['p99_ms']:.1f}ms err={r['errors']} peak={r['peak_rss_mb']:.1f}MB "
                      f"cpu={r['cpu_ms_per_req']:.3f}ms/req", flush=True)
        time.sleep(10)
        res["after_rss_mb"], res["after_pss_mb"] = rss(pid) / 2**20, pss(pid) / 2**20
        res["peak_rss_mb"] = max(p["peak_rss_mb"] for p in res["phases"])
    finally:
        stop(proc)
    res["requests_ok"] = 201 + sum(p["requests"] - p["errors"] for p in res["phases"])
    res["usage_rows"] = usage_rows(cfg)
    return res

def summary(rounds):
    """Median and range of every number over the rounds; lists are summed up element by element."""
    first = rounds[0]
    if isinstance(first, dict):
        return {k: summary([r[k] for r in rounds]) for k in first}
    if isinstance(first, list):
        return [summary(list(items)) for items in zip(*rounds)]
    if isinstance(first, (bool, str)) or min(rounds) == max(rounds):
        return first
    return {"median": statistics.median(rounds), "min": min(rounds), "max": max(rounds)}


def baseline(levels, quick):
    """Mock upstream alone: the ceiling every router is measured under."""
    out = []
    for stream in ("false", "true"):
        for c in levels:
            n = max(500 if quick else 3000, c * (20 if quick else 60))
            r = loadgen("http://127.0.0.1:20199/v1/chat/completions", CHAT % stream, c, n)
            r.update(concurrency=c, stream=stream == "true")
            out.append(r)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--routers", default="node,go,rs")
    ap.add_argument("--levels", default="1,10,50,100")
    ap.add_argument("--rounds", type=int, default=5)
    ap.add_argument("--out", default=os.path.join(REPO, "docs", "BENCHMARK.json"))
    ap.add_argument("--quick", action="store_true")
    a = ap.parse_args()
    levels = [int(x) for x in a.levels.split(",")]
    for port, name in ((20128, "node"), (20141, "go"), (20140, "rs")):
        if http_ok(f"http://127.0.0.1:{port}/health", 1) or http_ok(f"http://127.0.0.1:{port}/api/health", 1):
            sys.exit(f"port {port} ({name}) is busy: stop running instances first")
    if not http_ok("http://127.0.0.1:20199/v1/models", 2):
        sys.exit("mock upstream not running on :20199 (bench/target/release/mock-upstream)")
    report = {
        "date": time.strftime("%Y-%m-%d %H:%M"),
        "machine": {"cpus": psutil.cpu_count(), "ram_gb": round(psutil.virtual_memory().total / 2**30, 1),
                    "kernel": os.uname().release, "load_avg_at_start": os.getloadavg()},
        "baseline_mock": baseline(levels, a.quick),
        "routers": {},
    }
    names = a.routers.split(",")
    rounds = {name: [] for name in names}
    for i in range(a.rounds):
        for name in names[i % len(names):] + names[:i % len(names)]:
            print(f"== round {i + 1}: {name}", flush=True)
            rounds[name].append(bench_router(name, ROUTERS[name], levels, a.quick))
    report["routers"] = {name: {"summary": summary(r), "rounds": r} for name, r in rounds.items()}
    report["machine"]["load_avg_at_end"] = os.getloadavg()
    with open(a.out, "w") as f:
        json.dump(report, f, indent=1)
    print(f"wrote {a.out}")


if __name__ == "__main__":
    main()
