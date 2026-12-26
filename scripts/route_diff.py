#!/usr/bin/env python3
"""Go -> Rust route parity check.

1. Extracts every (method, path) the Go router registers (static parse of the
   registration files in 9router-go-ref/internal/handlers, chi `r.Route` prefixes
   and `const ...Path = "..."` identifiers resolved).
2. Probes a running rs-router (and optionally a running 9router-go on the same
   DB) with a dashboard session cookie + API key, and classifies each route.

A route is MISSING on a server when it answers 405, 501, a framework 404
(empty or non-JSON body), or the SPA HTML for an API path. Routes whose
handler acts on the process (shutdown, update, restart, db import/reset) are
never probed and are listed as such.

usage: scripts/route_diff.py --rs http://127.0.0.1:20150 [--go http://127.0.0.1:20151]
                            [--password 123456] [--key sk-benchmark-test-key] [--md docs/ROUTE_DIFF.md]
"""
import argparse, http.cookiejar, json, os, re, sys, urllib.error, urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REF = os.path.abspath(os.path.join(ROOT, "..", "9router-go-ref", "internal", "handlers"))
FILES = ["router.go", "router_routes.go", "router_dashboard_routes.go", "dashboard/routes.go"]
METHODS = {"Get": "GET", "Post": "POST", "Put": "PUT", "Patch": "PATCH", "Delete": "DELETE",
           "Options": "OPTIONS", "Head": "HEAD", "HandleFunc": "ANY", "Handle": "ANY"}
CALL = re.compile(r'\b(?:r|router|mux)\.(Get|Post|Put|Patch|Delete|Options|Head|HandleFunc|Handle)\(\s*([^,]+?)\s*,')
ROUTE = re.compile(r'\b(?:r|router)\.Route\(\s*"([^"]+)"\s*,\s*func')
DANGEROUS = re.compile(r'shutdown|restart|/update|upgrade|/import|reset|restore|logout|/kill|uninstall|'
                       r'/db/|database|/password|/vacuum|wipe|purge|/delete-all|/clear|/stop|/exit')


def consts():
    out = {}
    pat = re.compile(r'\b(\w+)\s*=\s*"(/[^"]*)"')
    for root, _, files in os.walk(REF):
        for f in files:
            if f.endswith(".go") and not f.endswith("_test.go"):
                for m in pat.finditer(open(os.path.join(root, f), encoding="utf-8").read()):
                    out.setdefault(m.group(1), m.group(2))
    return out


def resolve(expr, cmap):
    parts = [p.strip() for p in expr.split("+")]
    out = ""
    for p in parts:
        if p.startswith('"') and p.endswith('"'):
            out += p[1:-1]
        else:
            name = p.split(".")[-1]
            if name not in cmap:
                return None
            out += cmap[name]
    return out


def strip_comments(src):
    return re.sub(r"//[^\n]*", lambda m: " " * len(m.group(0)), src)


def prefix_spans(src):
    """(start, end, prefix) for every `r.Route("/p", func(...) {...})` body."""
    spans = []
    for m in ROUTE.finditer(src):
        i = src.index("{", m.end())
        depth, j = 0, i
        while j < len(src):
            if src[j] == "{":
                depth += 1
            elif src[j] == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        spans.append((i, j, m.group(1)))
    return spans


def go_routes():
    cmap, routes, unresolved = consts(), set(), []
    for rel in FILES:
        src = strip_comments(open(os.path.join(REF, rel), encoding="utf-8").read())
        spans = prefix_spans(src)
        for m in CALL.finditer(src):
            path = resolve(m.group(2), cmap)
            if path is None:
                unresolved.append(f"{rel}: {m.group(0)}")
                continue
            prefix = "".join(p for (s, e, p) in spans if s < m.start() < e)
            routes.add((METHODS[m.group(1)], prefix + path, rel))
    return sorted(routes, key=lambda r: (r[1], r[0])), unresolved


def concrete(path):
    path = re.sub(r"\{\w+:\[0-9\][^}]*\}", "1", path)
    path = re.sub(r"\{[^}]+\}", "rdx", path)
    return path.replace("/*", "/rdx")


class Server:
    def __init__(self, base, password, key):
        self.base, self.key = base.rstrip("/"), key
        self.jar = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar))
        status, _, body = self.call("POST", "/api/auth/login", {"password": password})
        if status != 200:
            sys.exit(f"login failed on {base}: {status} {body[:200]}")

    def call(self, method, path, body=None):
        data = json.dumps(body if body is not None else {}).encode() if method in ("POST", "PUT", "PATCH") else None
        req = urllib.request.Request(self.base + path, data=data, method=method)
        req.add_header("Authorization", f"Bearer {self.key}")
        if data is not None:
            req.add_header("Content-Type", "application/json")
        try:
            with self.opener.open(req, timeout=8) as r:
                return r.status, r.headers.get("content-type", ""), r.read(1 << 20).decode("utf-8", "replace")
        except urllib.error.HTTPError as e:
            return e.code, e.headers.get("content-type", ""), e.read(1 << 20).decode("utf-8", "replace")
        except Exception as e:
            return 0, "", f"{type(e).__name__}: {e}"


def shape(v, depth=0):
    if depth > 4:
        return "…"
    if isinstance(v, dict):
        return {k: shape(x, depth + 1) for k, x in v.items()}
    if isinstance(v, list):
        return [shape(v[0], depth + 1)] if v else []
    return {bool: "bool", int: "num", float: "num", str: "str", type(None): "null"}[type(v)]


def shape_diff(go, rs, at=""):
    """Differences that a client would notice: missing/extra keys, changed kinds."""
    out = []
    if isinstance(go, dict) and isinstance(rs, dict):
        for k in go.keys() - rs.keys():
            out.append(f"missing `{at}.{k}`")
        for k in rs.keys() - go.keys():
            out.append(f"extra `{at}.{k}`")
        for k in go.keys() & rs.keys():
            out += shape_diff(go[k], rs[k], f"{at}.{k}")
    elif isinstance(go, list) and isinstance(rs, list):
        if go and rs:
            out += shape_diff(go[0], rs[0], at + "[]")
    elif "null" in (go, rs) or go == "…" or rs == "…":
        pass
    elif type(go) is not type(rs) or (isinstance(go, str) and go != rs):
        out.append(f"`{at or '.'}` is {kind(rs)} (go: {kind(go)})")
    return out


def kind(s):
    return "object" if isinstance(s, dict) else "array" if isinstance(s, list) else s


def json_body(r):
    if r[0] != 200 or "json" not in r[1]:
        return None
    try:
        return json.loads(r[2])
    except ValueError:
        return None


def missing(status, ctype, body, path):
    if status in (405, 501) or status == 0:
        return True
    if status == 404:
        b = body.strip()
        return not (b.startswith("{") or b.startswith("["))
    api = path.startswith(("/api/", "/v1/")) or not path.endswith((".html", "/"))
    return status == 200 and "text/html" in ctype and api and path not in ("/", "/login", "/dashboard")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rs", required=True)
    ap.add_argument("--go")
    ap.add_argument("--password", default="123456")
    ap.add_argument("--key", default="sk-benchmark-test-key")
    ap.add_argument("--md", default=os.path.join(ROOT, "docs", "ROUTE_DIFF.md"))
    a = ap.parse_args()
    routes, unresolved = go_routes()
    rs = Server(a.rs, a.password, a.key)
    go = Server(a.go, a.password, a.key) if a.go else None
    rows, skipped = [], []
    for method, path, src in routes:
        if DANGEROUS.search(path):
            skipped.append((method, path, src))
            continue
        probe = method if method != "ANY" else "GET"
        url = concrete(path)
        rs_r = rs.call(probe, url)
        go_r = go.call(probe, url) if go else None
        diffs = []
        if go_r and probe == "GET":
            gj, rj = json_body(go_r), json_body(rs_r)
            if gj is not None and rj is not None:
                diffs = shape_diff(shape(gj), shape(rj))
            elif gj is not None and rs_r[0] == 200:
                diffs = [f"rs answers non-JSON `{rs_r[1]}`"]
        rows.append({"method": method, "path": path, "src": src, "rs": rs_r[0], "go": go_r[0] if go_r else None,
                     "rs_missing": missing(*rs_r, url), "go_missing": missing(*go_r, url) if go_r else False,
                     "status_differs": bool(go_r) and go_r[0] != rs_r[0], "shape": diffs[:12],
                     "rs_body": rs_r[2][:160]})
    gaps = [r for r in rows if r["rs_missing"] and not r["go_missing"]]
    shapes = [r for r in rows if r["shape"]]
    status = [r for r in rows if r["status_differs"] and not r["rs_missing"] and not r["go_missing"]]
    lines = [f"# Route parity: rs-router vs 9router-go", "",
             f"Go registrations parsed: {len(routes)} ({len(unresolved)} unresolved expressions); "
             f"probed {len(rows)}, skipped as process-affecting {len(skipped)}.", "",
             f"**Missing on rs-router (present on Go): {len(gaps)}**", "",
             "| method | path | rs status | go status | registered in |", "|---|---|---|---|---|"]
    for r in gaps:
        lines.append(f"| {r['method']} | `{r['path']}` | {r['rs']} | {r['go']} | {r['src']} |")
    lines += ["", f"## JSON shape differs on GET (both 200 JSON, same seed DB): {len(shapes)}", ""]
    for r in shapes:
        lines.append(f"- `{r['path']}`: " + "; ".join(r["shape"]))
    lines += ["", f"## Status code differs (route exists on both): {len(status)}", "",
              "| method | path | rs | go |", "|---|---|---|---|"]
    for r in status:
        lines.append(f"| {r['method']} | `{r['path']}` | {r['rs']} | {r['go']} |")
    lines += ["", "## Not probed (process-affecting)", ""] + [f"- {m} `{p}` ({s})" for m, p, s in skipped]
    if unresolved:
        lines += ["", "## Unresolved Go registrations", ""] + [f"- `{u}`" for u in unresolved]
    os.makedirs(os.path.dirname(a.md), exist_ok=True)
    open(a.md, "w").write("\n".join(lines) + "\n")
    json.dump(rows, open(os.path.splitext(a.md)[0] + ".json", "w"), indent=1)
    print(f"go routes {len(routes)}, probed {len(rows)}, rs missing {len(gaps)}, shape diffs {len(shapes)}, "
          f"status diffs {len(status)}, skipped {len(skipped)}, unresolved {len(unresolved)}")


if __name__ == "__main__":
    main()
