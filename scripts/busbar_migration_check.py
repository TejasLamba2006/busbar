#!/usr/bin/env python3
"""Proves that a Busbar database opened by rs-router and opened again by Busbar loses nothing.

Busbar's own repos (scripts/busbar_migration_fixture.mjs) fill a throwaway data dir with every table and
Busbar-only field, rs-router opens it and changes a few things over its HTTP API, then Busbar reads it back.
Run it without internet, so no provider can be reached:

    unshare -rn python3 scripts/busbar_migration_check.py <rs-router binary>

Needs node (22.5+) and a Busbar checkout (default ~/Desktop/Source-Codes/busbar, or BUSBAR_DIR).
"""
import copy, http.cookiejar, http.server, json, os, shutil, signal, socket, sqlite3, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RS = os.path.abspath(sys.argv[1])
BUSBAR = os.environ.get("BUSBAR_DIR", os.path.expanduser("~/Desktop/Source-Codes/busbar"))
PASSWORD = "busbar-password-1"
MOCK, PORT = 9912, 20128
failures = []

# The columns of each Busbar table that hold JSON, compared parsed (key order is not data).
JSON_COLUMNS = {
    "settings": {"data"}, "providerConnections": {"data"}, "providerNodes": {"data"}, "proxyPools": {"data"},
    "apiKeys": {"accessAllow", "allowedEndpoints", "tokenSaverSettings"}, "combos": {"models"}, "kv": {"value"},
    "usageHistory": {"tokens", "meta"}, "usageDaily": {"data"}, "requestDetails": {"data"},
    "modelCapabilityEvidence": {"evidence"}, "activityLog": {"meta"}, "_meta": set(),
}
PRIMARY_KEYS = {
    "_meta": ("key",), "settings": ("id",), "providerConnections": ("id",), "providerNodes": ("id",), "proxyPools": ("id",),
    "apiKeys": ("id",), "combos": ("id",), "kv": ("scope", "key"), "usageHistory": ("id",), "usageDaily": ("dateKey",),
    "requestDetails": ("id",), "modelCapabilityEvidence": ("provider", "model", "connectionId", "capability"), "activityLog": ("id",),
}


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
        out = json.dumps({"id": "x", "object": "chat.completion", "model": "m", "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4},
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


def inside_tmp(*paths):
    """Never let a process near the owner's real data: every directory handed to one must lie under .tmp/."""
    allowed = os.path.realpath(os.path.join(ROOT, ".tmp")) + os.sep
    for path in paths:
        if not path or not (os.path.realpath(path) + os.sep).startswith(allowed):
            raise SystemExit(f"refusing to run: {path!r} is not inside {allowed}")


def start(data, home, log):
    inside_tmp(data, home)
    env = {**os.environ, "HOME": home, "DATA_DIR": data, "HOST": "127.0.0.1", "PORT": str(PORT)}
    process = subprocess.Popen([RS, "serve"], cwd=home, env=env, stdout=log, stderr=log, start_new_session=True)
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
    raise SystemExit("rs-router did not start")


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


def busbar(mode, data, work, *extra):
    inside_tmp(data, work)
    done = subprocess.run(["node", os.path.join(ROOT, "scripts/busbar_migration_fixture.mjs"), mode, data, work, *extra, BUSBAR],
                          capture_output=True, text=True)
    if done.returncode:
        raise SystemExit(f"busbar {mode} failed:\n{done.stderr[-3000:]}")
    return json.loads(done.stdout)


def dump(db):
    """Every table as {primary key: row}, JSON columns parsed."""
    connection = sqlite3.connect(db)
    connection.row_factory = sqlite3.Row
    tables = {}
    for table, keys in PRIMARY_KEYS.items():
        found = connection.execute("select 1 from sqlite_master where type='table' and name=?", (table,)).fetchone()
        rows = {}
        for row in connection.execute(f'select * from "{table}"') if found else ():
            row = dict(row)
            rows[tuple(row[k] for k in keys)] = row
        tables[table] = rows
    return tables


def columns(db):
    """Busbar's tables as (name, type, not null, default, primary key position) per column, plus the index names."""
    connection = sqlite3.connect(db)
    out = {t: [tuple(r[1:]) for r in connection.execute(f'pragma table_info("{t}")')] for t in PRIMARY_KEYS}
    return out, {r[0] for r in connection.execute("select name from sqlite_master where type='index'")}


def parsed(table, row):
    out = dict(row)
    for column in JSON_COLUMNS[table]:
        if isinstance(out.get(column), str):
            try:
                out[column] = json.loads(out[column])
            except ValueError:
                pass
    return out


def deep_diff(want, got, path=""):
    if isinstance(want, dict) and isinstance(got, dict):
        return [d for k in sorted(set(want) | set(got)) for d in deep_diff(want.get(k, "<absent>"), got.get(k, "<absent>"), f"{path}.{k}")]
    return [] if want == got else [f"{path}: want {json.dumps(want)[:160]} got {json.dumps(got)[:160]}"]


def compare_tables(before, after, touched, created, only=None, loose=False):
    """Busbar's columns of every row must come back as written; `touched` rows as patched, `created` rows may be new."""
    for table, rows in before.items():
        if only and table not in only:
            continue
        problems = []
        for key, row in rows.items():
            found = after[table].get(key)
            if found is None:
                problems.append(f"{key} is gone")
                continue
            patch = touched.get((table, key)) or ((lambda row: row) if loose else None)  # loose: JSON compared parsed
            if patch:
                want = patch(parsed(table, row))
                got = parsed(table, {c: found.get(c) for c in row})
                for column in want:
                    if table == "settings" and column == "data":  # rs-router adds its own keys; every Busbar key must stay
                        want[column] = {k: v for k, v in want[column].items() if got[column].get(k) != v}
                        got[column] = {k: got[column].get(k) for k in want[column]}
                    if want[column] != got.get(column):
                        problems.extend(f"{key}.{column}{d}" for d in deep_diff(want[column], got.get(column))[:6])
            else:
                for column, value in row.items():
                    if found.get(column) != value:
                        problems.append(f"{key}.{column}\n        was {str(value)[:400]}\n        now {str(found.get(column))[:400]}")
        extra = [k for k in after[table] if k not in rows and (table, k) not in created and (table, "*") not in created]
        if extra and table not in ("_meta",):
            problems.append(f"unexpected new rows {extra[:5]}")
        check(f"table {table}: {len(rows)} rows come back as written", not problems, "\n      " + "\n      ".join(problems[:8]))


def main():
    subprocess.run(["ip", "link", "set", "lo", "up"], check=False)
    try:
        socket.create_connection(("1.1.1.1", 443), 2).close()
        raise SystemExit("internet is reachable; run under `unshare -rn`")
    except OSError:
        pass
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", MOCK), Upstream).serve_forever, daemon=True).start()
    os.makedirs(os.path.join(ROOT, ".tmp"), exist_ok=True)
    root = tempfile.mkdtemp(prefix="busbar-migrate-", dir=os.path.join(ROOT, ".tmp"))
    home, data, work = os.path.join(root, "home"), os.path.join(root, "data"), os.path.join(root, "work")
    os.makedirs(home)
    db = os.path.join(data, "db", "data.sqlite")
    log = open(os.path.join(root, "log"), "w+")
    running = None
    try:
        ids = busbar("fill", data, work, f"http://127.0.0.1:{MOCK}/v1")
        check("busbar: filled every table through its own repos", True)
        view_before = busbar("read", data, work)
        before = dump(db)
        schema_before, indexes_before = columns(db)
        check("busbar: schema version 5 stamped", before["_meta"][("backupSchemaVersion",)]["value"] == "5")
        empty = [t for t, rows in before.items() if not rows]
        check("busbar: no table left empty", not empty, str(empty))
        shutil.copytree(data, data + ".busbar-copy")

        running = start(data, home, log)
        browser = Client()
        check("rs-router: login with Busbar's bcrypt password", browser.call("POST", "/api/auth/login", {"password": PASSWORD})[0] == 200)
        keys = ids["keys"]
        touched, created = {}, {("activityLog", "*")}  # rs-router logs its own activity there

        def call(name, method, path, body=None, headers=None, ok=(200, 201)):
            status, answer = browser.call(method, path, body, headers)
            check(f"rs-router: {name}", status in ok, f"{status} {str(answer)[:300]}")
            return answer

        # Reads first: a dashboard visit must not rewrite anything.
        for path in ("/api/settings", "/api/providers", "/api/connections", "/api/combos", "/api/keys", "/api/provider-nodes",
                     "/api/proxy-pools", "/api/models/alias", "/api/models/custom", "/api/models/disabled"):
            call(f"GET {path}", "GET", path, ok=(200, 404))

        patch = {"cavemanLevel": "full", "comboStickyRoundRobinLimit": 9, "providerStrategies": {"openai": {"fallbackStrategy": "fill-first", "futureProviderField": [1, 2]}}}
        call("PATCH /api/settings", "PATCH", "/api/settings", patch)
        touched[("settings", (1,))] = lambda row: {"data": {**row["data"], **patch}}

        conn = ids["connection"]
        call("PUT connection (rename, merge providerSpecificData)", "PUT", f"/api/connections/{conn}",
             {"name": "bb one renamed", "providerSpecificData": {"addedByRs": 1}})

        def connection(row):
            data = copy.deepcopy(row["data"])
            data["providerSpecificData"]["addedByRs"] = 1
            data["backoffLevel"] = 0  # the chat below succeeded, which clears the health state like Busbar's own success path
            return {"name": "bb one renamed", "data": data, "provider": row["provider"], "authType": row["authType"], "priority": row["priority"], "isActive": row["isActive"], "email": row["email"]}
        touched[("providerConnections", (conn,))] = connection

        made = call("POST /api/connections (oauth with email)", "POST", "/api/connections",
                    {"provider": "claude", "authType": "oauth", "name": "rs oauth", "data": {"email": "Rs@Example.com", "accessToken": "at-rs", "refreshToken": "rt-rs"}})
        created.add(("providerConnections", "*"))
        call("PUT connection (deactivate)", "PUT", f"/api/connections/{made['id']}", {"isActive": False})

        node = ids["node"]
        call("PUT provider node (rename)", "PUT", f"/api/provider-nodes/{node}",
             {"name": "Busbar Node renamed", "prefix": "bbn", "baseUrl": f"http://127.0.0.1:{MOCK}/v1", "apiType": "chat"})
        touched[("providerNodes", (node,))] = lambda row: {"name": "Busbar Node renamed", "data": {**row["data"]}}

        def renamed_node(row):  # editing a node rewrites providerSpecificData.nodeName of its connections
            data = copy.deepcopy(row["data"])
            data["providerSpecificData"]["nodeName"] = "Busbar Node renamed"
            return {"data": data}
        sibling = next(c["id"] for c in view_before["providerConnections"] if c["name"] == "bb two")
        touched[("providerConnections", (sibling,))] = renamed_node
        touched[("providerConnections", (conn,))] = lambda row: {**connection(row), **renamed_node({"data": connection(row)["data"]})}

        pool = ids["pool"]
        call("PUT proxy pool", "PUT", f"/api/proxy-pools/{pool}", {"name": "pool renamed", "proxyUrl": "http://user:pw@127.0.0.1:9"})
        touched[("proxyPools", (pool,))] = lambda row: {"data": {**row["data"], "name": "pool renamed"}}

        listed = call("GET combos", "GET", "/api/combos")
        combos = {c["name"]: c for c in (listed if isinstance(listed, list) else listed["combos"])}
        call("PUT combo (models)", "PUT", f"/api/combos/{combos['my-combo']['id']}", {"name": "my-combo", "models": ["bbn/m1"]})
        touched[("combos", (combos["my-combo"]["id"],))] = lambda row: {"models": ["bbn/m1"], "kind": row["kind"], "name": "my-combo"}

        call("PUT alias", "PUT", "/api/models/alias", {"model": "bbn/m1", "alias": "quick"})
        created.add(("kv", ("modelAliases", "quick")))
        created.add(("kv", ("modelHealth.audit", "log")))
        call("PUT disabled models", "PUT", "/api/models/disabled/bbn", {"models": ["m1", "m2"]})
        touched[("kv", ("disabledModels", "bbn"))] = lambda row: {"value": ["m1", "m2"]}

        client_key = keys["client"]["id"]
        call("PUT key (rename)", "PUT", f"/api/keys/{client_key}", {"name": "client renamed"})
        touched[("apiKeys", (client_key,))] = lambda row: {"name": "client renamed"}
        call("PUT key toggle off and on", "PUT", f"/api/keys/{keys['restricted']['id']}/toggle", {"isActive": False})
        call("PUT key toggle on", "PUT", f"/api/keys/{keys['restricted']['id']}/toggle", {"isActive": True})
        call("PUT key limits", "PUT", f"/api/keys/{keys['endpoints']['id']}", {"rateLimitRPM": 5})
        created_key = call("POST /api/keys", "POST", "/api/keys", {"name": "rs key"})
        created.add(("apiKeys", "*"))

        listed = call("GET /api/connections (freepi row)", "GET", "/api/connections?provider=free-pi")
        names = [c.get("name") for c in (listed if isinstance(listed, list) else listed.get("connections", []))]
        check("rs-router: the freepi row is listed under free-pi", "free pi" in names, str(names))
        freepi = next(c["id"] for c in view_before["providerConnections"] if c["name"] == "free pi")
        call("PUT connection of the freepi row", "PUT", f"/api/connections/{freepi}", {"name": "free pi renamed"})
        touched[("providerConnections", (freepi,))] = lambda row: {"name": "free pi renamed", "provider": "freepi", "data": row["data"]}

        before_requests = len(Upstream.seen)
        status, answer = Client().call("POST", "/v1/chat/completions", {"model": "bbn/m1", "max_tokens": 5, "messages": [{"role": "user", "content": "ping"}]},
                                      {"authorization": f"Bearer {keys['plain']['key']}"})
        check("rs-router: chat through a Busbar key and node reached upstream", status == 200 and "pong" in json.dumps(answer) and len(Upstream.seen) > before_requests,
              f"{status} {str(answer)[:300]} {Upstream.seen[-1:]}")
        touched[("_meta", ("totalRequestsLifetime",))] = lambda row: {"value": str(int(row["value"]) + 1)}  # the chat above is one request
        created.update({("usageHistory", "*"), ("usageDaily", "*"), ("requestDetails", "*")})
        time.sleep(1.5)
        stop(running)
        running = None

        after = dump(db)
        compare_tables(before, after, touched, created)
        schema_after, indexes_after = columns(db)
        changed = [t for t, cols in schema_before.items() if schema_after[t][:len(cols)] != cols]
        check("schema: every Busbar column keeps its type, default and key", not changed, str(changed))
        dropped = sorted(indexes_before - indexes_after)  # rs-router drops idx_uh_provider on purpose; Busbar adds it back when it opens the file
        added = sorted(set(after["settings"][(1,)] and json.loads(after["settings"][(1,)]["data"])) - set(json.loads(before["settings"][(1,)]["data"])))
        print(f"info  settings keys rs-router added: {added}")
        tables = [r[0] for r in sqlite3.connect(db).execute("select name from sqlite_master where type='table'") if r[0] not in PRIMARY_KEYS]
        print(f"info  tables rs-router added: {len(tables)}")
        check("database integrity", sqlite3.connect(db).execute("pragma integrity_check").fetchone()[0] == "ok")
        view_after = busbar("read", data, work)
        check("busbar: opens the database again and reads every repo", True)
        check(f"schema: Busbar's indexes are back after it opened the file (rs-router dropped {dropped})", not indexes_before - columns(db)[1])
        for section in ("proxyPools", "combos", "modelAliases", "customModels", "mitmAlias", "pricing", "capabilityEvidence", "activity"):
            check(f"busbar view {section}: {len(view_before[section])} entries", len(view_after[section]) >= len(view_before[section]))

        def by_id(rows):
            return {row["id"]: row for row in rows}

        accounts = {c["name"]: c for c in view_after["providerConnections"]}
        check("busbar view: a connection rs-router created keeps its email", accounts.get("rs oauth", {}).get("email") == "Rs@Example.com", str(accounts.get("rs oauth")))
        check("busbar view: a connection of provider ollama-cloud stays ollama-cloud", accounts["ollama cloud"]["provider"] == "ollama-cloud")
        check("busbar view: a connection of provider freepi stays freepi", accounts["free pi renamed"]["provider"] == "freepi")
        check("busbar view: Busbar's own oauth connection keeps its email", accounts["claude acct"]["email"] == "Person@Example.com")
        nodes = by_id(view_after["providerNodes"])
        check("busbar view: node keeps serviceKinds and unknown fields after an rs-router edit",
              nodes[node].get("serviceKinds") == ["llm", "embedding"] and nodes[node].get("futureNodeField") == {"a": 1}, str(nodes[node]))
        old_keys, new_keys = by_id(view_before["apiKeys"]), by_id(view_after["apiKeys"])
        for name, key in keys.items():
            was, now = old_keys[key["id"]], new_keys[key["id"]]
            ignore = {"name"} if name == "client" else set()
            ignore |= {"isActive"} if name == "restricted" else set()
            same = {k: was[k] for k in was if k not in ignore} == {k: now[k] for k in now if k not in ignore}
            check(f"busbar view: key {name} keeps access, endpoints, client email, token saver settings and limits", same, f"\n      {was}\n      {now}")
        check("busbar view: disabled models of every scope", view_after["disabledModels"]["global"].get("openai") == view_before["disabledModels"]["global"].get("openai")
              and all(view_after["disabledModels"][k] == v for k, v in view_before["disabledModels"].items() if k != "global"))
        check("busbar view: request details and usage history readable", "error" not in view_after["requestDetails"] and len(view_after["usageHistory"]) >= 3)

        # Backup export and import (nr-api/src/system/database_export.rs) on a pristine copy.
        pristine = data + ".busbar-copy"
        running = start(pristine, home, log)
        browser = Client()
        browser.call("POST", "/api/auth/login", {"password": PASSWORD})
        status, backup = browser.call("GET", "/api/settings/database")
        check("backup: export", status == 200 and isinstance(backup, dict), f"{status} {str(backup)[:200]}")
        status, answer = browser.call("POST", "/api/settings/database", backup)
        check("backup: import of that export", status == 200, f"{status} {str(answer)[:300]}")
        time.sleep(0.5)
        stop(running)
        running = None
        restored = dump(os.path.join(pristine, "db", "data.sqlite"))

        compare_tables(before, restored, {}, set(), only=("apiKeys", "providerConnections", "providerNodes", "proxyPools", "combos", "settings", "kv"),
                       loose=True)

        # The other direction: a database rs-router created is a database Busbar can open.
        fresh = os.path.join(root, "fresh")
        running = start(fresh, home, log)
        stop(running)
        running = None
        view = busbar("read", fresh, work)
        check("busbar: opens a database rs-router created and reads every repo", isinstance(view["settings"], dict))
        check("busbar: filled its additive tables and columns into it",
              all(columns(os.path.join(fresh, "db", "data.sqlite"))[0][t] for t in ("activityLog", "modelCapabilityEvidence")) and
              "accessRestricted" in {c[0] for c in columns(os.path.join(fresh, "db", "data.sqlite"))[0]["apiKeys"]})
    except BaseException:
        log.seek(0)
        print("".join(log.readlines()[-30:]))
        raise
    finally:
        if running:
            stop(running)
        if os.environ.get("BUSBAR_KEEP"):
            print("kept", root)
        else:
            shutil.rmtree(root, ignore_errors=True)
    print(f"\n{len(failures)} failed" if failures else "\nall passed")
    sys.exit(bool(failures))


main()
