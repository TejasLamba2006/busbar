"""Strict fake upstream for every host: DNS on :53, HTTP on :80, HTTPS on :443, all at MOCK_IP.

Validates Chat Completions, Messages, Responses and Gemini requests and answers in the same format.
Every request is appended to <dir>/seen.jsonl. Runs only inside the sealed namespace check.py builds.
"""
import gzip, http.server, json, os, re, socket, socketserver, ssl, struct, subprocess, sys, threading, time

MOCK_IP = '9.9.9.9'
D = sys.argv[1]
LOG = open(D + '/seen.jsonl', 'a', buffering=1)
lock = threading.Lock()
ctxs = {}
ARG = '{"tz":"UTC"}'


def openssl(*args):
    subprocess.run(('openssl',) + args, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def ctx_for(host):
    with lock:
        if host in ctxs:
            return ctxs[host]
        f = f"{D}/certs/{host.replace('*', '_')}"
        with open(f + '.ext', 'w') as ext:
            ext.write(f'subjectAltName=DNS:{host}\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n')
        openssl('req', '-new', '-key', D + '/leaf.key', '-subj', '/CN=mock', '-out', f + '.csr')
        openssl('x509', '-req', '-in', f + '.csr', '-CA', D + '/ca.pem', '-CAkey', D + '/ca.key',
                '-set_serial', str(len(ctxs) + 1000), '-days', '2', '-sha256', '-extfile', f + '.ext', '-out', f + '.pem')
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(f + '.pem', D + '/leaf.key')
        ctx.set_alpn_protocols(['http/1.1'])
        ctxs[host] = ctx
        return ctx


def sse(events, named=False):
    return ''.join((f"event: {e['type']}\n" if named else '') + 'data: ' + json.dumps(e) + '\n\n' for e in events)


def asks_time(tools):
    """Whether the client's own tool is offered. Some gateways add tools of theirs to every request."""
    text = json.dumps(tools or []).lower()
    return 'get_time' in text or 'gettime' in text or alias(tools) != 'get_time'


def alias(tools):
    """The name the gateway gave the client's tool: opencode's free models get f1, f2, ... instead."""
    for t in tools or []:
        fn = t.get('function') or t
        if re.fullmatch(r'f\d+', fn.get('name') or '') and 'tz' in json.dumps(fn.get('parameters') or {}):
            return fn['name']
    return 'get_time'


def reply(host, path, raw, method):
    try:
        j = json.loads(raw)
    except Exception:
        j = None
    if not isinstance(j, dict):
        j = None
    lp = path.split('?')[0].lower()
    J, S = 'application/json', 'text/event-stream'
    bad = lambda m: (400, J, json.dumps({'error': {'message': 'mock strict: ' + m, 'type': 'invalid_request_error', 'code': 'invalid_request'}}))
    if method == 'GET':
        if 'models' in lp:
            return 200, J, json.dumps({'object': 'list', 'data': [{'id': 'mock-live', 'object': 'model'}], 'models': []})
        return 200, J, '{}'
    if 'token' in lp and 'count' not in lp and (j is None or 'messages' not in j):
        return 200, J, json.dumps({'access_token': 'mock-access', 'refresh_token': 'mock-refresh', 'id_token': '', 'expires_in': 3600,
                                   'token_type': 'Bearer', 'token': 'mock-access', 'expires_at': int(time.time()) + 3600})
    gem = 'generatecontent' in lp
    stream = 'stream' in lp if gem else bool(j and j.get('stream'))
    if j is None:
        return 404, J, '{"error":{"message":"mock: body is not json"}}'
    if gem:
        inner = j.get('request', j)
        wrap = 'request' in j or 'v1internal' in lp
        for k in ('stream', 'messages', 'tool_choice', 'max_tokens', 'temperature', 'stream_options'):
            if k in inner or k in j:
                return bad(f'Unknown name "{k}"')
        if not inner.get('contents'):
            return bad('contents missing')
        part = {'functionCall': {'name': 'get_time', 'args': {'tz': 'UTC'}}} if asks_time(inner.get('tools')) else {'text': 'pong-ok'}
        o = {'candidates': [{'content': {'role': 'model', 'parts': [part]}, 'finishReason': 'STOP', 'index': 0}],
             'usageMetadata': {'promptTokenCount': 11, 'candidatesTokenCount': 7, 'totalTokenCount': 18}, 'modelVersion': 'mock', 'responseId': 'r1'}
        if wrap:
            o = {'response': o}
        if stream:
            return 200, S, 'data: ' + json.dumps(o) + '\n\n'
        return 200, J, json.dumps(o)
    tools = asks_time(j.get('tools')) and j.get('tool_choice') != 'none'
    if lp.endswith('/responses') or ('input' in j and 'messages' not in j):
        if 'messages' in j:
            return bad('messages on /responses')
        tc = j.get('tool_choice')
        if isinstance(tc, dict) and tc.get('type') == 'function' and not tc.get('name'):
            return bad('tool_choice.name missing')
        for t in j.get('tools') or []:
            if t.get('type') == 'function' and not t.get('name'):
                return bad('tools[].name missing')
        for k in ('max_tokens', 'reasoning_effort', 'stream_options'):
            if k in j:
                return bad(f'unknown parameter {k}')
        item = ({'type': 'function_call', 'id': 'fc_1', 'call_id': 'call_1', 'name': alias(j.get('tools')), 'arguments': ARG, 'status': 'completed'} if tools else
                {'type': 'message', 'id': 'm1', 'role': 'assistant', 'status': 'completed', 'content': [{'type': 'output_text', 'text': 'pong-ok', 'annotations': []}]})
        done = {'id': 'resp_1', 'object': 'response', 'created_at': 1, 'status': 'completed', 'model': j.get('model'), 'output': [item],
                'usage': {'input_tokens': 11, 'output_tokens': 7, 'total_tokens': 18}}
        if not stream:
            return 200, J, json.dumps(done)
        ev = [{'type': 'response.created', 'response': {**done, 'status': 'in_progress', 'output': []}}]
        if tools:
            ev += [{'type': 'response.output_item.added', 'output_index': 0, 'item': {**item, 'arguments': ''}},
                   {'type': 'response.function_call_arguments.delta', 'output_index': 0, 'item_id': 'fc_1', 'delta': ARG},
                   {'type': 'response.function_call_arguments.done', 'output_index': 0, 'item_id': 'fc_1', 'arguments': ARG},
                   {'type': 'response.output_item.done', 'output_index': 0, 'item': item}]
        else:
            ev += [{'type': 'response.output_item.added', 'output_index': 0, 'item': {**item, 'content': []}},
                   {'type': 'response.output_text.delta', 'output_index': 0, 'content_index': 0, 'item_id': 'm1', 'delta': 'pong-ok'},
                   {'type': 'response.output_item.done', 'output_index': 0, 'item': item}]
        return 200, S, sse(ev + [{'type': 'response.completed', 'response': done}], True)
    if 'count_tokens' in lp:
        return 200, J, '{"input_tokens":5}'
    if lp.endswith('/messages') or 'anthropic_version' in j:
        if not j.get('max_tokens'):
            return bad('max_tokens required')
        if any(m.get('role') not in ('user', 'assistant') for m in j.get('messages', [])):
            return bad('role')
        if j.get('tools') and any('function' in t for t in j['tools']):
            return bad('openai tools on messages')
        if 'stream_options' in j:
            return bad('stream_options: Extra inputs')
        nm = next((t.get('name') for t in j.get('tools') or [] if 'get_time' in t.get('name', '').lower() or 'gettime' in t.get('name', '').lower()), 'get_time')
        blk = {'type': 'tool_use', 'id': 'toolu_1', 'name': nm, 'input': {'tz': 'UTC'}} if tools else {'type': 'text', 'text': 'pong-ok'}
        msg = {'id': 'msg_1', 'type': 'message', 'role': 'assistant', 'model': j.get('model'), 'content': [blk],
               'stop_reason': 'tool_use' if tools else 'end_turn', 'stop_sequence': None, 'usage': {'input_tokens': 11, 'output_tokens': 7}}
        if not stream:
            return 200, J, json.dumps(msg)
        return 200, S, sse([
            {'type': 'message_start', 'message': {**msg, 'content': [], 'stop_reason': None, 'usage': {'input_tokens': 11, 'output_tokens': 0}}},
            {'type': 'content_block_start', 'index': 0, 'content_block': {**blk, 'input': {}} if tools else {'type': 'text', 'text': ''}},
            {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'input_json_delta', 'partial_json': ARG} if tools else {'type': 'text_delta', 'text': 'pong-ok'}},
            {'type': 'content_block_stop', 'index': 0},
            {'type': 'message_delta', 'delta': {'stop_reason': msg['stop_reason'], 'stop_sequence': None}, 'usage': {'output_tokens': 7}},
            {'type': 'message_stop'}], True)
    if 'messages' in j:
        for t in j.get('tools') or []:
            if 'function' not in t and t.get('type') != 'custom':
                return bad('tools[].function missing')
        if tools and host == 'api.openai.com' and re.search(r'(^|/)gpt-(5[.-]([4-9]|\d\d)|[6-9])', str(j.get('model')), re.I):
            return bad('Function tools are not supported, use /v1/responses')
        tc = j.get('tool_choice')
        if isinstance(tc, dict) and tc.get('type') == 'function' and not (tc.get('function') or {}).get('name'):
            return bad('tool_choice.function.name')
        if isinstance(tc, dict) and tc.get('type') in ('tool', 'any'):
            return bad('claude tool_choice on chat')
        call = [{'index': 0, 'id': 'call_1', 'type': 'function', 'function': {'name': alias(j.get('tools')), 'arguments': ARG}}]
        us = {'prompt_tokens': 11, 'completion_tokens': 7, 'total_tokens': 18}
        if lp.endswith('/api/chat'):
            o = {'model': j.get('model'), 'message': {'role': 'assistant', 'content': '' if tools else 'pong-ok',
                                                      **({'tool_calls': [{'function': {'name': 'get_time', 'arguments': {'tz': 'UTC'}}}]} if tools else {})},
                 'done': True, 'done_reason': 'stop', 'prompt_eval_count': 11, 'eval_count': 7}
            return 200, 'application/x-ndjson' if stream else J, json.dumps(o) + '\n'
        base = {'id': 'chatcmpl-1', 'created': 1, 'model': j.get('model')}
        fin = 'tool_calls' if tools else 'stop'
        if not stream:
            message = {'role': 'assistant', 'content': None if tools else 'pong-ok',
                       **({'tool_calls': [{k: v for k, v in call[0].items() if k != 'index'}]} if tools else {})}
            return 200, J, json.dumps({**base, 'object': 'chat.completion', 'choices': [{'index': 0, 'message': message, 'finish_reason': fin}], 'usage': us})
        chunk = lambda d, f=None: {**base, 'object': 'chat.completion.chunk', 'choices': [{'index': 0, 'delta': d, 'finish_reason': f}]}
        ev = [chunk({'role': 'assistant', 'content': ''}), chunk({'tool_calls': call} if tools else {'content': 'pong-ok'}), chunk({}, fin)]
        if (j.get('stream_options') or {}).get('include_usage'):
            ev.append({**base, 'object': 'chat.completion.chunk', 'choices': [], 'usage': us})
        return 200, S, sse(ev) + 'data: [DONE]\n\n'
    return 404, J, json.dumps({'error': {'message': 'mock: unknown protocol ' + lp}})


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *a):
        pass

    def go(self):
        n = self.headers.get('content-length')
        raw = b''
        if n:
            raw = self.rfile.read(int(n))
        elif 'chunked' in (self.headers.get('transfer-encoding') or ''):
            while True:
                k = int(self.rfile.readline().split(b';')[0], 16)
                raw += self.rfile.read(k)
                self.rfile.readline()
                if not k:
                    break
        try:
            if self.headers.get('content-encoding') == 'gzip':
                raw = gzip.decompress(raw)
        except Exception:
            pass
        host = (self.headers.get('host') or '').split(':')[0]
        try:
            st, ct, b = reply(host, self.path, raw, self.command)
        except Exception as e:
            st, ct, b = 500, 'application/json', json.dumps({'error': {'message': 'mock crash ' + repr(e)}})
        b = b.encode()
        with lock:
            LOG.write(json.dumps({'m': self.command, 'host': host, 'path': self.path, 'h': {k.lower(): v for k, v in self.headers.items()},
                                  'b': raw.decode('utf8', 'replace')[:60000], 'st': st, 'r': b[:200].decode() if st >= 400 else ''}) + '\n')
        self.send_response(st)
        self.send_header('content-type', ct)
        self.send_header('content-length', str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    do_GET = do_POST = do_PUT = do_DELETE = do_PATCH = go


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    request_queue_size = 256

    def __init__(self, addr, tls):
        self.tls = tls
        super().__init__(addr, Handler)

    def finish_request(self, sock, addr):
        if self.tls:
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(D + '/leaf.pem', D + '/leaf.key')

            def sni(conn, name, _):
                if name:
                    conn.context = ctx_for(name)

            ctx.sni_callback = sni
            ctx.set_alpn_protocols(['http/1.1'])
            try:
                sock.settimeout(60)
                sock = ctx.wrap_socket(sock, server_side=True)
            except Exception:
                return
        try:
            Handler(sock, addr, self)
        except Exception:
            pass


def dns():
    u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    u.bind(('127.0.0.1', 53))
    while True:
        q, a = u.recvfrom(1500)
        try:
            e = 12
            while q[e]:
                e += q[e] + 1
            qt = struct.unpack('>H', q[e + 1:e + 3])[0]
            ans = b'\xc0\x0c' + struct.pack('>HHIH', 1, 1, 60, 4) + socket.inet_aton(MOCK_IP) if qt == 1 else b''
            u.sendto(q[:2] + b'\x81\x80' + struct.pack('>HHHH', 1, 1 if ans else 0, 0, 0) + q[12:e + 5] + ans, a)
        except Exception:
            pass


threading.Thread(target=dns, daemon=True).start()
threading.Thread(target=Server((MOCK_IP, 80), False).serve_forever, daemon=True).start()
https = Server((MOCK_IP, 443), True)
print('mock up', flush=True)
https.serve_forever()
