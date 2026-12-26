#!/usr/bin/env python3
"""Proves the Node 9Router -> rs-router switch and the way back on a throwaway data dir.

Node creates the data through its own API, rs-router opens the same directory, then Node opens it again.
Run it without internet, so no provider or token endpoint can be reached:

    unshare -rn python3 scripts/node_migration_check.py <rs-router binary>

Needs a Node 9Router install in ~/nr-bench (see bench/compare.py).
"""
import http.cookiejar, http.server, json, os, shutil, signal, socket, sqlite3, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.request

RS = os.path.abspath(sys.argv[1])
BENCH = os.path.expanduser("~/nr-bench")
PKG = os.path.join(BENCH, "node", "node_modules", "9router")
PASSWORD = "migrated-password-1"
MOCK, PORT = 9912, 20128
failures = []


def check(name, ok, detail=""):
    print(("ok    " if ok else "FAIL  ") + name + (f"  {detail}" if detail and not ok else ""))
    if not ok:
        failures.append(name)


class Upstream(http.server.BaseHTTPRequestHandler):
    seen = []

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        Upstream.seen.append((self.path, self.headers.get("authorization"), body.get("model")))
        usage = {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
        if body.get("stream"):
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.end_headers()
            for delta, finish in (({"role": "assistant", "content": "pong"}, None), ({}, "stop")):
                chunk = {"id": "x", "object": "chat.completion.chunk", "model": "m", "usage": usage if finish else None,
                         "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.write(b"data: [DONE]\n\n")
            return
        out = json.dumps({"id": "x", "object": "chat.completion", "model": "m", "usage": usage,
                          "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"}, "finish_reason": "stop"}]}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)


class Client:
    def __init__(self):
        self.jar = http.cookiejar.CookieJar()
        self.http = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar))

    def call(self, method, path, body=None, headers=None):
        request = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}", method=method,
                                         data=None if body is None else json.dumps(body).encode(),
                                         headers={"content-type": "application/json", **(headers or {})})
        try:
            with self.http.open(request, timeout=40) as response:
                status, raw = response.status, response.read()
        except urllib.error.HTTPError as error:
            status, raw = error.code, error.read()
        try:
            return status, json.loads(raw)
        except ValueError:
            return status, raw.decode(errors="replace")


def start(command, cwd, env, log):
    process = subprocess.Popen(command, cwd=cwd, env={**os.environ, **env}, stdout=log, stderr=log, start_new_session=True)
    for _ in range(600):
        try:
            socket.create_connection(("127.0.0.1", PORT), 0.2).close()
            if Client().call("GET", "/api/health")[0] == 200:
                return process
        except OSError:
            pass
        if process.poll() is not None:
            break
        time.sleep(0.1)
    raise SystemExit(f"{command[0]} did not start")


def stop(process):
    os.killpg(process.pid, signal.SIGTERM)
    try:
        process.wait(15)
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    for _ in range(100):
        try:
            socket.create_connection(("127.0.0.1", PORT), 0.2).close()
            time.sleep(0.1)
        except OSError:
            return


def rows(db):
    connection = sqlite3.connect(db)
    names = [n for (n,) in connection.execute("select name from sqlite_master where type='table' and name not like 'sqlite_%'")]
    return {n: connection.execute(f'select count(*) from "{n}"').fetchone()[0] for n in names}


def names(models):
    return tuple(json.loads(models) if isinstance(models, str) else models)


def listing(client, connections="/api/providers"):
    """What the dashboard shows, reduced to fields both apps share."""
    def items(path, member):  # Node wraps lists in an object, the Go dashboard API mostly does not.
        answer = client.call("GET", path)[1]
        return answer if isinstance(answer, list) else answer[member]

    settings = client.call("GET", "/api/settings")[1]
    aliases = client.call("GET", "/api/models/alias")[1]
    return {
        "providers": sorted((p["id"], p["provider"], p.get("name"), bool(p.get("isActive", True))) for p in items(connections, "connections")),
        "combos": sorted((c["name"], names(c["models"])) for c in items("/api/combos", "combos")),
        "keys": sorted((k["id"], k["name"]) for k in items("/api/keys", "keys")),
        "nodes": sorted((n["id"], n.get("name")) for n in items("/api/provider-nodes", "nodes")),
        "pools": sorted((p["id"], p.get("name")) for p in items("/api/proxy-pools", "proxyPools")),
        "aliases": aliases.get("aliases", aliases) if isinstance(aliases, dict) else aliases,
        "strategy": settings.get("comboStrategy"),
    }


def chat(name, key, model, client=None):
    client = client or Client()
    auth = {"authorization": f"Bearer {key}"}
    message = {"model": model, "max_tokens": 20, "messages": [{"role": "user", "content": "ping"}]}
    before = len(Upstream.seen)
    status, body = client.call("POST", "/v1/chat/completions", {**message, "stream": False}, auth)
    check(f"{name}: chat {model}", status == 200 and "pong" in json.dumps(body), f"{status} {str(body)[:300]}")
    status, body = client.call("POST", "/v1/messages", {**message, "stream": True}, {**auth, "x-api-key": key})
    check(f"{name}: messages stream {model}", status == 200 and "pong" in str(body) and "message_stop" in str(body), f"{status} {str(body)[:300]}")
    return Upstream.seen[before:]


def main():
    subprocess.run(["ip", "link", "set", "lo", "up"], check=False)
    try:
        socket.create_connection(("1.1.1.1", 443), 2).close()
        raise SystemExit("internet is reachable; run under `unshare -rn`")
    except OSError:
        pass
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", MOCK), Upstream).serve_forever, daemon=True).start()
    root = tempfile.mkdtemp(prefix="nr-migrate-")
    home = os.path.join(root, "home")
    data = os.path.join(home, ".9router")
    db = os.path.join(data, "db", "data.sqlite")
    log = open(os.path.join(root, "log"), "w+")
    # The server file, not cli.js: the CLI kills every process whose command line mentions 9router.
    server = next(f for f in ("custom-server.js", "server.js") if os.path.exists(os.path.join(PKG, "app", f)))
    node = ["node", server]
    node_env = {"HOME": home, "PORT": str(PORT), "HOSTNAME": "127.0.0.1", "NODE_ENV": "production",
                "NODE_PATH": os.path.join(data, "runtime", "node_modules")}
    running = None
    try:
        shutil.copytree(os.path.join(BENCH, "node-home"), home, symlinks=True)
        shutil.rmtree(os.path.join(data, "db"), ignore_errors=True)
        running = start(node, os.path.join(PKG, "app"), node_env, log)
        browser = Client()
        check("node: login", browser.call("POST", "/api/auth/login", {"password": "123456"})[0] == 200)

        def make(path, body, *found):
            status, answer = browser.call("POST", path, body)
            check(f"node: POST {path} {body.get('name') or body.get('provider')}", status in (200, 201), f"{status} {str(answer)[:300]}")
            for part in found:
                answer = answer[part] if isinstance(answer, dict) and part in answer else {}
            return answer

        base = f"http://127.0.0.1:{MOCK}/v1"
        custom = make("/api/provider-nodes", {"name": "Bench Node", "prefix": "bn", "apiType": "chat", "baseUrl": base, "type": "openai-compatible"}, "node", "id")
        make("/api/providers", {"provider": custom, "apiKey": "sk-custom", "name": "custom one", "priority": 1})
        make("/api/providers", {"provider": custom, "apiKey": "sk-custom-2", "name": "custom two", "priority": 2})
        for provider in ("openai", "anthropic", "deepseek", "gemini", "openrouter"):
            make("/api/providers", {"provider": provider, "apiKey": f"sk-{provider}", "name": f"{provider} main"})
        make("/api/combos", {"name": "my-combo", "models": ["bn/some-model", "openai/gpt-4o"]})
        make("/api/proxy-pools", {"name": "pool", "proxyUrl": "http://user:pw@127.0.0.1:9"})
        browser.call("PUT", "/api/models/alias", {"model": "bn/some-model", "alias": "fast"})
        browser.call("PATCH", "/api/settings", {"comboStrategy": "round-robin"})
        key = make("/api/keys", {"name": "client key"}, "key")
        chat("node", key, "bn/some-model")
        status, answer = browser.call("PATCH", "/api/settings", {"currentPassword": "123456", "newPassword": PASSWORD})
        check("node: change password", status == 200, f"{status} {str(answer)[:200]}")
        browser = Client()
        check("node: login with new password", browser.call("POST", "/api/auth/login", {"password": PASSWORD})[0] == 200)
        before = listing(browser)
        time.sleep(1)
        stop(running)
        counted = rows(db)
        print("node wrote:", {k: v for k, v in counted.items() if v})

        rs = {"HOME": home, "DATA_DIR": data, "HOST": "127.0.0.1", "PORT": str(PORT)}
        running = start([RS, "serve"], root, rs, log)
        after = listing(browser, "/api/connections")
        check("rs-router: Node's browser session still works", bool(after["providers"]))
        for part in before:
            check(f"rs-router: same {part}", before[part] == after[part], f"\n      node {before[part]}\n      rs   {after[part]}")
        check("rs-router: old password refused", Client().call("POST", "/api/auth/login", {"password": "123456"})[0] == 401)
        check("rs-router: password works", Client().call("POST", "/api/auth/login", {"password": PASSWORD})[0] == 200)
        for model in ("bn/some-model", "my-combo", "fast"):
            calls = chat("rs-router", key, model)
            check(f"rs-router: {model} reached upstream with stored credentials",
                  bool(calls) and all(c[1] in ("Bearer sk-custom", "Bearer sk-custom-2") and c[2] == "some-model" for c in calls), str(calls))
        time.sleep(1.5)
        stop(running)
        now = rows(db)
        lost = {t: (n, now.get(t)) for t, n in counted.items() if now.get(t, 0) < n}
        check("rs-router: no table lost rows", not lost, str(lost))
        check("rs-router: usage was recorded", now["usageHistory"] >= counted["usageHistory"] + 6, f"{counted['usageHistory']} -> {now['usageHistory']}")
        check("database integrity", sqlite3.connect(db).execute("pragma integrity_check").fetchone()[0] == "ok")

        running = start(node, os.path.join(PKG, "app"), node_env, log)
        browser = Client()
        check("rollback: Node login", browser.call("POST", "/api/auth/login", {"password": PASSWORD})[0] == 200)
        back = listing(browser)
        for part in before:
            check(f"rollback: same {part}", before[part] == back[part], f"\n      before {before[part]}\n      after  {back[part]}")
        chat("rollback", key, "bn/some-model")
    except BaseException:
        log.seek(0)
        print("".join(log.readlines()[-30:]))
        raise
    finally:
        if running:
            stop(running)
        shutil.rmtree(root, ignore_errors=True)
    print(f"\n{len(failures)} failed" if failures else "\nall passed")
    sys.exit(bool(failures))


main()
