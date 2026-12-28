"""Proves that providers work end to end against a strict fake upstream, with no internet.

A Busbar server is started on a throwaway database with one mock connection per provider, then sent
every request kind below. The outer process builds and makes a temp directory; the inner one runs in
a new user, network, mount and PID namespace where every host name resolves to mock.py.
"""
import argparse, concurrent.futures, json, os, pwd, re, shutil, signal, sqlite3, subprocess, sys, tempfile, time
import urllib.error, urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
CLIENT_KEY = 'sk-mockclientkey0000000000000000000'
UNSHARE = ['unshare', '-rnm', '--pid', '--fork', '--mount-proc', '--kill-child']

# The mock never sees, or cannot read, what these send. Protocols it does see but does not know are
# detected from its answer.
NOT_COVERED = {
    **dict.fromkeys(('cursor',), 'HTTP/2 protobuf stream'),
    **dict.fromkeys(('bedrock', 'bedrock-xai'), 'AWS signed requests with a secret key pair'),
    **dict.fromkeys(('deepseek-web', 'gemini-web'), 'browser session protocol'),
    **dict.fromkeys(('agy-acp', 'devin-cli', 'opencode-acp'), 'drives a command line program on this machine'),
    **dict.fromkeys(('anthropic-compatible', 'openai-compatible'), 'template for a custom endpoint, it has no URL of its own'),
    **dict.fromkeys(('autoclaw', 'chatgpt', 'qoder', 'qoder-cn', 'qoder-team', 'zed'), 'needs an account login the check cannot make up'),
    **dict.fromkeys(('mimo-free', 'mmf', 'perch'), 'handshake before the first request'),
    'freebuff': 'its request body is not JSON',
    'google-ai-plan': 'its reply stream is a protocol the mock does not speak',
    'ollama-local': 'calls a server on this machine, not a host name',
}

CHAT, MSG, RESP = '/v1/chat/completions', '/v1/messages', '/v1/responses'
_SCHEMA = {'type': 'object', 'properties': {'tz': {'type': 'string'}}, 'required': ['tz']}
CLAUDE_TOOLS = [{'name': 'get_time', 'description': 'time', 'input_schema': _SCHEMA}]
CHAT_TOOLS = [{'type': 'function', 'function': {'name': 'get_time', 'description': 'time', 'parameters': _SCHEMA}}]
RESP_TOOLS = [{'type': 'function', 'name': 'get_time', 'description': 'time', 'parameters': _SCHEMA}]


def user(text):
    return [{'role': 'user', 'content': text}]


def history(text):
    return user(text) + [
        {'role': 'assistant', 'content': [{'type': 'text', 'text': 'ok'}, {'type': 'tool_use', 'id': 'toolu_9', 'name': 'get_time', 'input': {'tz': 'UTC'}}]},
        {'role': 'user', 'content': [{'type': 'tool_result', 'tool_use_id': 'toolu_9', 'content': '09:41'}]}]


# name -> (path, expects a tool call, body(model, prompt))
CASES = {
    'chat-json': (CHAT, False, lambda m, t: {'model': m, 'messages': [{'role': 'system', 'content': 'be brief'}] + user(t), 'max_tokens': 200, 'temperature': 0}),
    'chat-stream': (CHAT, False, lambda m, t: {'model': m, 'messages': user(t), 'stream': True, 'temperature': 0.5}),
    'chat-stream-tools': (CHAT, True, lambda m, t: {'model': m, 'messages': user(t), 'max_tokens': 200, 'tools': CHAT_TOOLS,
                                                    'tool_choice': {'type': 'function', 'function': {'name': 'get_time'}}, 'stream': True}),
    'msg-stream': (MSG, False, lambda m, t: {'model': m, 'messages': user(t), 'max_tokens': 300, 'stream': True}),
    'msg-json-tools': (MSG, True, lambda m, t: {'model': m, 'messages': history(t), 'max_tokens': 300, 'tools': CLAUDE_TOOLS, 'system': 'be brief'}),
    'msg-stream-tools': (MSG, True, lambda m, t: {'model': m, 'messages': user(t), 'max_tokens': 300, 'tools': CLAUDE_TOOLS,
                                                  'tool_choice': {'type': 'tool', 'name': 'get_time'}, 'stream': True}),
    'resp-stream-tools': (RESP, True, lambda m, t: {'model': m, 'input': t, 'tools': RESP_TOOLS, 'stream': True}),
}


def parse_args(argv):
    p = argparse.ArgumentParser(prog='scripts/provider_check/run.sh', description='Check providers against a fake upstream (Linux only).')
    p.add_argument('providers', nargs='*', metavar='provider-id')
    p.add_argument('--model', action='append', default=[], help='check this model id instead of the picked ones; repeatable')
    p.add_argument('--all', action='store_true', help='check every provider the server lists')
    p.add_argument('--bin', help='server binary to check (default: cargo build -p busbar-server)')
    p.add_argument('--node', help='also run the Node app in this folder (the one holding custom-server.js) and compare')
    p.add_argument('--expect-url', action='append', default=[], help='fail unless the upstream URL contains this; repeat for more lanes')
    p.add_argument('--expect-key-header', action='append', default=[], help='fail unless the key is sent in this header; repeat for more lanes')
    args = p.parse_args(argv)
    if args.all == bool(args.providers):
        p.error('name providers or pass --all')
    if (args.model or args.expect_url or args.expect_key_header) and len(args.providers) != 1:
        p.error('--model, --expect-url and --expect-key-header need exactly one provider')
    return args


def outer(argv):
    args = parse_args(argv)
    missing = [tool for tool in ('unshare', 'ip', 'mount', 'openssl') if not shutil.which(tool)]
    if missing or not sys.platform.startswith('linux') or subprocess.run(UNSHARE + ['true'], capture_output=True).returncode:
        sys.exit('provider check cannot run here: it needs Linux with unprivileged user namespaces, ip, mount and openssl'
                 + (f' (missing: {", ".join(missing)})' if missing else ''))
    node = os.path.abspath(args.node) if args.node else ''
    if node and not os.path.isfile(node + '/custom-server.js'):
        sys.exit(f'--node: no custom-server.js in {node}')
    if args.bin:
        binary = Path(args.bin).resolve()
        if not binary.is_file():
            sys.exit(f'--bin: no such file: {binary}')
    else:
        if subprocess.run(['cargo', 'build', '-p', 'busbar-server'], cwd=REPO).returncode:
            sys.exit('cargo build -p busbar-server failed')
        binary = (REPO / os.environ.get('CARGO_TARGET_DIR', 'target')).resolve() / 'debug' / 'busbar'
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    with tempfile.TemporaryDirectory(prefix='provider-check-') as tmp:
        os.symlink(binary, tmp + '/busbar')
        env = {**os.environ, 'PROVIDER_CHECK_DIR': tmp, 'PROVIDER_CHECK_NODE': node, 'PROVIDER_CHECK_HOME': os.path.expanduser('~')}
        return subprocess.run(UNSHARE + [sys.executable, str(HERE / 'check.py')] + argv, env=env).returncode


def mount(*args):
    subprocess.run(('mount',) + args, check=True)


def openssl(*args):
    subprocess.run(('openssl',) + args, check=True, capture_output=True)


def seal(tmp, real_home):
    """Only loopback exists; hide the resolver sockets and both real data directories."""
    subprocess.run(['ip', 'link', 'set', 'lo', 'up'], check=True)
    subprocess.run(['ip', 'addr', 'add', '9.9.9.9/32', 'dev', 'lo'], check=True)
    homes = {real_home, pwd.getpwuid(os.getuid()).pw_dir}
    for d in ['/run/systemd/resolve', '/run/nscd'] + [f'{h}/{n}' for h in homes for n in ('.busbar', '.9router')]:
        if os.path.isdir(d):
            mount('-t', 'tmpfs', 'none', d)
    resolv = os.path.realpath('/etc/resolv.conf')
    if not os.path.exists(resolv):
        os.makedirs(os.path.dirname(resolv), exist_ok=True)
        open(resolv, 'w').close()
    Path(tmp, 'resolv.conf').write_text('nameserver 127.0.0.1\n')
    mount('--bind', tmp + '/resolv.conf', resolv)


def make_certs(tmp):
    os.makedirs(tmp + '/certs')
    ec = ('-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes')
    openssl('req', '-x509', *ec, '-keyout', tmp + '/ca.key', '-out', tmp + '/ca.pem', '-days', '2', '-subj', '/CN=provider-check-ca')
    openssl('req', *ec, '-keyout', tmp + '/leaf.key', '-out', tmp + '/leaf.csr', '-subj', '/CN=localhost')
    Path(tmp, 'leaf.ext').write_text('subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\n')
    openssl('x509', '-req', '-in', tmp + '/leaf.csr', '-CA', tmp + '/ca.pem', '-CAkey', tmp + '/ca.key', '-set_serial', '1',
            '-days', '2', '-sha256', '-extfile', tmp + '/leaf.ext', '-out', tmp + '/leaf.pem')


class Server:
    """A Busbar (or Node) server on a data directory, stopped on exit."""

    def __init__(self, tmp, data, port, node=''):
        env = {'PATH': os.environ['PATH'], 'HOME': tmp + '/home', 'SSL_CERT_FILE': tmp + '/ca.pem',
               'NODE_EXTRA_CA_CERTS': tmp + '/ca.pem', 'LANG': 'C.UTF-8', 'DATA_DIR': data, 'PORT': str(port)}
        if node:
            env.update(NODE_ENV='production', HOSTNAME='127.0.0.1',
                       NODE_PATH=f'{node}/node_modules:{os.path.dirname(os.path.dirname(node))}/node_modules')
            cmd, cwd = ['node', '--dns-result-order=ipv4first', '--max-old-space-size=1500', 'custom-server.js'], node
        else:
            cmd, cwd = [tmp + '/busbar', '--host', '127.0.0.1', '--port', str(port), 'serve'], tmp
        self.name = 'Node' if node else 'server'
        self.log = f'{tmp}/{self.name}.log'
        self.url = f'http://127.0.0.1:{port}'
        self.process = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=open(self.log, 'a'), stderr=subprocess.STDOUT)

    def __enter__(self):
        for _ in range(240):
            try:
                with urllib.request.urlopen(self.url + '/api/health', timeout=3) as r:
                    if r.status == 200:
                        return self
            except Exception:
                time.sleep(.5)
            if self.process.poll() is not None:
                break
        self.process.kill()
        sys.exit(f'{self.name} did not start:\n' + Path(self.log).read_text(errors='replace')[-2000:])

    def __exit__(self, *_):
        self.process.terminate()
        try:
            self.process.wait(15)
        except subprocess.TimeoutExpired:
            self.process.kill()

    def get(self, path):
        request = urllib.request.Request(self.url + path, headers={'authorization': 'Bearer ' + CLIENT_KEY})
        with urllib.request.urlopen(request, timeout=30) as r:
            return json.load(r)


def auth_type(provider):
    if provider.get('authType') == 'oauth' or provider.get('category') == 'oauth':
        return 'oauth'
    return 'cookie' if provider.get('category') == 'webCookie' else 'apikey'


NOW = '2026-01-01T00:00:00.000Z'


def close(db):
    db.commit()
    db.execute('pragma wal_checkpoint(truncate)')
    db.close()


def seed_settings(path):
    """No login and no key needed, no request rewriting; one client key."""
    db = sqlite3.connect(path)
    columns = {row[1] for row in db.execute('pragma table_info(apiKeys)')}
    key = {k: v for k, v in {'id': 'k1', 'key': CLIENT_KEY, 'name': 'main', 'machineId': 'm', 'isActive': 1, 'createdAt': NOW}.items() if k in columns}
    db.execute(f'insert into apiKeys({",".join(key)}) values({",".join("?" * len(key))})', list(key.values()))
    row = db.execute('select id,data from settings').fetchone()
    settings = json.loads(row[1]) if row else {}
    settings.update(requireLogin=False, requireApiKey=False, rtkEnabled=False, cavemanEnabled=False, ponytailEnabled=False,
                    autoUpdate=False, headroomEnabled=False)
    if row:
        db.execute('update settings set data=? where id=?', (json.dumps(settings), row[0]))
    else:
        db.execute('insert into settings(id,data) values(1,?)', (json.dumps(settings),))
    close(db)


def seed_connections(path, providers):
    db = sqlite3.connect(path)
    for p in providers:
        data = {'testStatus': 'active', 'projectId': 'mock-project', 'providerSpecificData': {
            'accountId': 'mockacct', 'region': 'us-east-1', 'projectId': 'mock-project', 'copilotToken': 'mock-copilot',
            'copilotTokenExpiresAt': 1893456000, 'resourceUrl': '', 'workspaceId': 'mock-ws', 'machineId': 'a' * 64,
            'azureEndpoint': 'https://mock.openai.azure.com', 'deployment': 'gpt-4o', 'chatgptAccountId': 'mockacct'}}
        if auth_type(p) == 'oauth':
            data.update(accessToken='mock-access', refreshToken='mock-refresh', expiresAt='2099-01-01T00:00:00.000Z')
        else:
            data['apiKey'] = 'sk-mock-' + p['id']
        db.execute('insert into providerConnections(id,provider,authType,name,priority,isActive,data,createdAt,updatedAt) values(?,?,?,?,?,?,?,?,?)',
                   ('conn-' + p['id'], p['id'], auth_type(p), p['id'], 1, 1, json.dumps(data), NOW, NOW))
    close(db)


def table(name):
    return json.loads((REPO / 'crates/busbar-providers/src' / name).read_text())


def pick_models(provider, served, kinds, renamed):
    """The first chat model, one of each family that is routed differently, and up to three renamed upstream."""
    prefix = provider['modelPrefix'] + '/'
    row = lambda rows: rows.get(provider['modelPrefix']) or rows.get(provider['id']) or {}
    # Decider and media models are listed with the chat ones but answer another endpoint.
    other = {model for model, kind in row(kinds).items() if kind != 'llm'}
    ids = [m[len(prefix):] for m in served if m.startswith(prefix) and m[len(prefix):] not in other]
    patterns = (r'', r'claude', r'(^|/)gpt-(5\.[4-9]|[6-9])', r'gemini')
    picked = [next((m for m in ids if re.search(p, m, re.I)), None) for p in patterns]
    picked += [m for m in ids if m in row(renamed)][:3]
    return list(dict.fromkeys(m for m in picked if m)) or ['mock-model']


def probe(url, target, provider, index, case, model):
    path, wants_tool, make = CASES[case]
    mark = f'PROBE:{target}:{provider["id"]}:{index}:{case}:'
    body = make(f'{provider["modelPrefix"]}/{model}', mark)
    request = urllib.request.Request(url + path, data=json.dumps(body).encode(), headers={
        'content-type': 'application/json', 'anthropic-version': '2023-06-01', 'authorization': 'Bearer ' + CLIENT_KEY})
    try:
        with urllib.request.urlopen(request, timeout=45) as r:
            status, raw = r.status, r.read()
    except urllib.error.HTTPError as e:
        status, raw = e.code, e.read()
    except Exception as e:
        status, raw = 0, repr(e).encode()
    text = raw.decode('utf8', 'replace')
    why = None
    if status != 200:
        why = f'answered {status}: {" ".join(text[:220].split())}'
    elif not (('get_time' in text and 'UTC' in text) if wants_tool else 'pong-ok' in text):
        why = 'the reply has no ' + ('tool call' if wants_tool else 'answer text')
    else:
        stream = body.get('stream')
        shape = {CHAT: ['chat.completion.chunk', '[DONE]'] if stream else ['"choices"', '"message"'],
                 MSG: ['message_start', 'content_block_delta', 'message_delta', 'message_stop'] if stream else ['"type":"message"', 'stop_reason'],
                 RESP: ['response.created', 'response.completed']}[path]
        lost = [word for word in shape if word not in text.replace('": ', '":')]
        if lost:
            why = 'the reply is missing ' + ', '.join(lost)
    return {'id': provider['id'], 'index': index, 'case': case, 'target': target, 'model': model, 'why': why}


def sent_requests(log):
    """(target, provider, index, case) -> the upstream requests that carried that probe."""
    sent = {}
    with open(log) as lines:
        for line in lines:
            entry = json.loads(line)
            mark = re.search(r'PROBE:(rust|node):([^:]+):(\d+):([a-z-]+):', entry['b'])
            if mark:
                sent.setdefault((mark[1], mark[2], int(mark[3]), mark[4]), []).append(entry)
    return sent


def where_key_went(entry):
    pattern = re.compile(r'sk-mock-|mock-access|mock-copilot')
    headers = [name for name, value in entry['h'].items() if pattern.search(value)]
    if headers:
        return headers[0]
    if pattern.search(entry['path']):
        return 'the URL'
    return 'the body' if pattern.search(entry['b']) else None


def judge(result, requests, args):
    """-> (status, detail); status is ok, FAIL, unknown (mock cannot read it) or no-tools."""
    if not requests:
        why = result['why']
        return ('FAIL', f'no request reached the upstream; {why}') if why else ('FAIL', 'replied without calling the upstream')
    last = requests[-1]
    url = f'{last["m"]} {last["host"]}{last["path"]}'
    key = where_key_went(last)
    called = f'{url}  key in {key}' if key else f'{url}  no key sent'
    why = result['why']
    if why:
        if 'mock: unknown protocol' in last['r'] or 'mock: body is not json' in last['r']:
            return 'unknown', f'{url}: {json.loads(last["r"])["error"]["message"]}'
        if CASES[result['case']][1] and not re.search(r'"tools"|functionDeclarations', last['b']):
            # Mirrors filter_chat_body in crates/busbar-executor/src/outbound_filter.rs.
            if result['id'] == 'cloudflare-ai':
                return 'no-tools', (f'{result["model"]} is not declared tool capable (explicit_tool_support in crates/busbar-providers/src/caps.rs),'
                                    f' so the server removed the tools before {url}')
            return 'FAIL', f'the server dropped the tools before {url}; {why}'
        refused = next((r['r'] for r in reversed(requests) if r['r']), '')
        return 'FAIL', f'{called}; {"mock refused: " + refused if refused else why}'
    if args.expect_url and not any(part in last['host'] + last['path'] for part in args.expect_url):
        return 'FAIL', f'called {url}, expected a URL containing {" or ".join(args.expect_url)}'
    if args.expect_key_header and (key or '').lower() not in [h.lower() for h in args.expect_key_header]:
        return 'FAIL', f'{url}: key sent in {key or "nothing"}, expected header {" or ".join(args.expect_key_header)}'
    return 'ok', called


def report(provider_id, results, sent, args, totals):
    """Prints one provider; returns passed, failed or not covered."""
    lines, verdicts, seen = [], [], set()
    for case in CASES:
        rows = [r for r in results if r['case'] == case and r['target'] == 'rust']
        judged = [(r, judge(r, sent.get(('rust', provider_id, r['index'], case)), args)) for r in rows]
        statuses = [status for _, (status, _) in judged]
        seen.update(statuses)
        verdict = next((s for s in ('FAIL', 'unknown', 'ok') if s in statuses), 'no-tools')
        verdicts.append(verdict)
        shown, detail = next((r, d) for r, (s, d) in judged if s == verdict)
        line = f'  {case:<18} {"not covered" if verdict == "unknown" else verdict:<5} '
        if verdict != 'ok':
            line += f'[{shown["model"]}; {statuses.count(verdict)} of {len(rows)} models] '
        line += detail
        for r, (status, why) in judged:
            if status == 'no-tools' and verdict == 'ok':
                line += f'\n  {"":<18} note  tools not sent: {why}'
        if args.node:
            node = [r for r in results if r['case'] == case and r['target'] == 'node']
            bad = [r for r in node if r['why']]
            line += f'\n  {"":<18} node  ' + (f'{len(bad)} of {len(node)} fail: [{bad[0]["model"]}] {bad[0]["why"]}' if bad else 'ok')
        lines.append(line)
    # A protocol the mock cannot read also fails in ways that never reach it, so nothing here is a verdict.
    unreadable = 'unknown' in seen and 'ok' not in seen
    for case in [] if unreadable else CASES:
        rows = [r for r in results if r['case'] == case and r['target'] == 'rust']
        totals[case][0] += sum(judge(r, sent.get(('rust', provider_id, r['index'], case)), args)[0] == 'ok' for r in rows)
        totals[case][1] += len(rows)
    outcome = 'not covered' if unreadable else 'failed' if 'FAIL' in verdicts else 'not covered' if 'unknown' in verdicts else 'passed'
    print(f'{provider_id}: {outcome}', *lines, sep='\n')
    return outcome


def inner(argv):
    args = parse_args(argv)
    tmp, args.node = os.environ['PROVIDER_CHECK_DIR'], os.environ['PROVIDER_CHECK_NODE']
    os.makedirs(tmp + '/home')
    os.makedirs(tmp + '/seed/db')
    seal(tmp, os.environ['PROVIDER_CHECK_HOME'])
    make_certs(tmp)
    mock = subprocess.Popen([sys.executable, str(HERE / 'mock.py'), tmp], stdout=subprocess.PIPE, text=True)
    if mock.stdout.readline() != 'mock up\n':
        sys.exit('the fake upstream did not start')

    database = tmp + '/seed/db/data.sqlite'
    with Server(tmp, tmp + '/seed', 20201):
        pass  # the first start creates the database
    seed_settings(database)
    with Server(tmp, tmp + '/seed', 20201) as server:
        catalog = server.get('/api/providers/catalog')
    listed = {p['id']: p for section in catalog['sections'] for p in section['providers']}
    listed.update((p['id'], p) for p in catalog['noAuth'])
    by_name = {p['modelPrefix']: p for p in listed.values()} | listed
    outcomes = {'passed': [], 'failed': [], 'not covered': []}
    wanted = []
    for name in sorted(listed) if args.all else args.providers:
        provider = by_name.get(name)
        if not provider:
            print(f'{name}: failed\n  not in the catalog this binary serves')
            outcomes['failed'].append(name)
            continue
        kinds = provider.get('serviceKinds') or ['llm']
        reason = NOT_COVERED.get(provider['id']) or (None if 'llm' in kinds else f'serves no chat ({", ".join(kinds)})')
        if reason:
            print(f'{provider["id"]}: not covered\n  {reason}')
            outcomes['not covered'].append(provider['id'])
        else:
            wanted.append(provider)

    totals = {case: [0, 0] for case in CASES}
    if wanted:
        seed_connections(database, wanted)
        with Server(tmp, tmp + '/seed', 20201) as server:
            served = [m['id'] for m in server.get('/v1/models')['data']]
        kinds, renamed = table('provider_model_kinds.json'), table('provider_model_upstream_ids.json')
        jobs = [(p, i, m) for p in wanted for i, m in enumerate(args.model or pick_models(p, served, kinds, renamed))]
        results = []
        targets = [('rust', '', 20202)] + ([('node', args.node, 20203)] if args.node else [])
        for case in CASES:
            for target, node, port in targets:
                # A fresh database per kind: one failure must not cool a connection down for the next.
                data = f'{tmp}/run-{target}'
                shutil.rmtree(data, ignore_errors=True)
                shutil.copytree(tmp + '/seed', data)
                with Server(tmp, data, port, node) as server, concurrent.futures.ThreadPoolExecutor(6) as pool:
                    results += pool.map(lambda job: probe(server.url, target, *job[:2], case, job[2]), jobs)
        sent = sent_requests(tmp + '/seen.jsonl')
        for line in Path(tmp, 'server.log').read_text(errors='replace').splitlines():
            if 'panic' in line:
                print('server panic:', line[:400])
        for p in wanted:
            outcomes[report(p['id'], [r for r in results if r['id'] == p['id']], sent, args, totals)].append(p['id'])
    mock.kill()

    print('\nrows that pass (provider and model pairs):')
    for case, (ok, run) in totals.items():
        print(f'  {case:<18} {ok} of {run}')
    for outcome, names in outcomes.items():
        print(f'{outcome}: {len(names)}' + (f' ({", ".join(names)})' if names and outcome != 'passed' else ''))
    return 1 if outcomes['failed'] else 0


if __name__ == '__main__':
    sys.exit((inner if 'PROVIDER_CHECK_DIR' in os.environ else outer)(sys.argv[1:]))
