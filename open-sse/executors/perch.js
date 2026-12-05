import { randomUUID } from "node:crypto";
import { BaseExecutor } from "./base.js";
import { PROVIDER_OAUTH } from "../config/providers.js";
import { getModelUpstreamId } from "../config/providerModels.js";
import { proxyAwareFetch } from "../utils/proxyFetch.js";

const OAUTH = PROVIDER_OAUTH.perch || {};
const APP = OAUTH.appUrl || "https://app.perchai.app";
const TICKET_URL = `${APP}/api/perch-terminal/turn-ticket`;
const CALL_URL = `${APP}/api/perch-terminal/model-call`;
const UA = `perchai-cli/${OAUTH.cliVersion || "unknown"}`;
const TICKET_CALLS = 40; // "standard" profile budget per ticket
const TICKET_TIMEOUT_MS = 8000;

// per access-token subject: { token, ticketId, runId, expiresAt, calls }
// ponytail: in-memory only, a restart just mints a new ticket.
const tickets = new Map();

export function resetPerchForTests() { tickets.clear(); }

const jsonError = (status, message, code = "perch_error") => ({
  response: new Response(JSON.stringify({ error: { message, type: code, code } }), {
    status,
    headers: { "content-type": "application/json" },
  }),
  url: CALL_URL,
  headers: {},
});

const baseHeaders = (accessToken) => ({
  "Content-Type": "application/json",
  Authorization: `Bearer ${accessToken}`,
  "User-Agent": UA,
  "x-perch-locale": "en",
});

async function postTicket(accessToken, body, proxyOptions) {
  const res = await proxyAwareFetch(TICKET_URL, {
    method: "POST",
    headers: baseHeaders(accessToken),
    body: JSON.stringify({ ...body, ticketClient: 2 }),
    signal: AbortSignal.timeout(TICKET_TIMEOUT_MS),
  }, proxyOptions);
  const json = await res.json().catch(() => null);
  return { res, json };
}

const toTicket = (j) => (j?.ok && j.ticket && j.ticketId && j.runId)
  ? { token: j.ticket, ticketId: j.ticketId, runId: j.runId, expiresAt: Date.parse(j.expiresAt) || Date.now() + 300_000, calls: 0 }
  : null;

// Reuse a live ticket, renew an exhausted/expiring one, else mint fresh. Returns { t } or { error }.
async function ensureTicket(accessToken, proxyOptions) {
  const cur = tickets.get(accessToken);
  if (cur && cur.expiresAt - Date.now() > 15_000 && cur.calls < TICKET_CALLS) return { t: cur };
  if (cur) {
    const r = await postTicket(accessToken, { renew: true, ticketId: cur.ticketId }, proxyOptions).catch(() => null);
    const t = r?.res.ok ? toTicket(r.json) : null;
    if (t) { tickets.set(accessToken, t); return { t }; }
    tickets.delete(accessToken);
  }
  const { res, json } = await postTicket(accessToken, { surface: "cli", profile: "standard" }, proxyOptions);
  if (res.status === 429) return { error: jsonError(429, json?.error || "Perch turn rate limit reached", json?.errorCode || "turn_rate_limited") };
  if (res.status === 401) return { error: jsonError(401, "Perch session expired. Sign in again.", "unauthorized") };
  const t = toTicket(json);
  if (!t) {
    // Server may run with tickets not enforced: proceed ticketless.
    if (res.ok && !json?.enforced) return { t: null };
    return { error: jsonError(res.ok ? 403 : res.status, json?.error || "Perch turn ticket refused", json?.errorCode || "ticket_refused") };
  }
  tickets.set(accessToken, t);
  return { t };
}

// OpenAI chat body → Perch model-call wrapper.
export function buildPerchBody(body, optionId, runId) {
  const request = {
    messages: body.messages || [],
    ...(body.tools?.length ? { tools: body.tools } : {}),
    ...(body.max_completion_tokens || body.max_tokens ? { maxOutputTokens: body.max_completion_tokens || body.max_tokens } : {}),
    ...(typeof body.temperature === "number" ? { temperature: body.temperature } : {}),
    ...(body.tool_choice ? { toolChoice: body.tool_choice } : {}),
    ...(body.response_format ? { responseFormat: body.response_format } : {}),
  };
  return {
    request,
    runId: runId || randomUUID(),
    lane: "chat",
    strictManual: !!optionId,
    preferredModelId: null,
    avoidModelIds: [],
    attribution: null,
    clientSurface: "cli",
    ...(optionId ? { manualModelOptionId: optionId } : {}),
  };
}

const chunk = (id, model, delta, finish = null, usage = null) =>
  `data: ${JSON.stringify({
    id, object: "chat.completion.chunk", created: Math.floor(Date.now() / 1000), model,
    choices: [{ index: 0, delta, finish_reason: finish }],
    ...(usage ? { usage } : {}),
  })}\n\n`;

const mapUsage = (u) => u && {
  prompt_tokens: u.inputTokens ?? u.promptTokens ?? u.prompt_tokens ?? 0,
  completion_tokens: u.outputTokens ?? u.completionTokens ?? u.completion_tokens ?? 0,
  total_tokens: u.totalTokens ?? u.total_tokens ?? ((u.inputTokens ?? 0) + (u.outputTokens ?? 0)),
};

// Perch `data: {type:...}` stream → OpenAI chat.completion.chunk SSE.
// Tool calls arrive as cumulative snapshots ({id,name,arguments,sealed}); emit only new argument bytes.
export function perchToOpenAIStream(upstream, model) {
  const id = `chatcmpl-${randomUUID()}`;
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  return new ReadableStream({
    async start(controller) {
      const emit = (s) => controller.enqueue(enc.encode(s));
      const sent = new Map(); // tool id → { index, argsLen }
      let buf = "";
      let started = false;
      let finished = false;
      const role = () => { if (!started) { started = true; emit(chunk(id, model, { role: "assistant", content: "" })); } };
      const toolDelta = (calls) => {
        for (const c of calls || []) {
          if (!c?.id || !c?.name) continue;
          const args = typeof c.arguments === "string" ? c.arguments : JSON.stringify(c.arguments ?? {});
          let s = sent.get(c.id);
          if (!s) {
            s = { index: sent.size, argsLen: 0 };
            sent.set(c.id, s);
            emit(chunk(id, model, { tool_calls: [{ index: s.index, id: c.id, type: "function", function: { name: c.name, arguments: "" } }] }));
          }
          if (args.length > s.argsLen && args.startsWith(args.slice(0, s.argsLen))) {
            emit(chunk(id, model, { tool_calls: [{ index: s.index, function: { arguments: args.slice(s.argsLen) } }] }));
            s.argsLen = args.length;
          }
        }
      };
      const finish = (reason, usage) => {
        if (finished) return;
        finished = true;
        role();
        emit(chunk(id, model, {}, reason, usage));
        emit("data: [DONE]\n\n");
      };
      const fail = (message) => {
        if (finished) return;
        finished = true;
        emit(`data: ${JSON.stringify({ error: { message, type: "perch_error" } })}\n\n`);
        emit("data: [DONE]\n\n");
      };
      const reader = upstream.getReader();
      try {
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          buf += dec.decode(value, { stream: true });
          const lines = buf.split("\n");
          buf = lines.pop() ?? "";
          for (const line of lines) {
            if (!line.startsWith("data:")) continue;
            let ev;
            try { ev = JSON.parse(line.slice(5).trim()); } catch { continue; }
            if (ev.type === "answer_delta" && typeof ev.text === "string") { role(); emit(chunk(id, model, { content: ev.text })); }
            else if (ev.type === "reasoning_delta" && typeof ev.text === "string") { role(); emit(chunk(id, model, { reasoning_content: ev.text })); }
            else if (ev.type === "tool_call_delta" || ev.type === "tool_use_end") { role(); toolDelta(ev.toolCalls); }
            else if (ev.type === "done") {
              // promo_overflow_decision = free promo quota spent; the server wants consent to bill
              // the paid card. We never send promoOverflowAccepted, so the user is not charged silently.
              if (ev.ok === false) fail(ev.errorCode === "promo_overflow_decision"
                ? "Perch free promo limit reached; continuing would bill your paid Perch plan. Pick another model."
                : String(ev.error || "Perch model call failed"));
              else { role(); toolDelta(ev.toolCalls); finish(sent.size ? "tool_calls" : "stop", mapUsage(ev.usage)); }
            } else if (ev.type === "error") fail(String(ev.message || "Perch stream error"));
            // stream_restart / retrying / model_call_failed: server-side failover, nothing to forward
          }
        }
        if (!finished) finish(sent.size ? "tool_calls" : "stop");
      } catch (e) {
        fail(e?.message || "Perch stream interrupted");
      } finally {
        controller.close();
      }
    },
  });
}

export class PerchExecutor extends BaseExecutor {
  constructor() {
    super("perch");
  }

  async execute({ model, body, credentials, signal, proxyOptions = null }) {
    const accessToken = credentials?.accessToken;
    if (!accessToken) return jsonError(401, "Perch session missing. Sign in again.", "unauthorized");

    let { t, error } = await ensureTicket(accessToken, proxyOptions);
    if (error) return error;

    const optionId = model === "auto" ? null : getModelUpstreamId("perch", model);
    const transformedBody = buildPerchBody(body, optionId, t?.runId);
    const send = (ticket) => proxyAwareFetch(CALL_URL, {
      method: "POST",
      headers: { ...baseHeaders(accessToken), Accept: "text/event-stream", ...(ticket ? { "x-perch-turn-ticket": ticket.token } : {}) },
      body: JSON.stringify(transformedBody),
      signal,
    }, proxyOptions);

    if (t) t.calls++;
    let res = await send(t);
    // Ticket rejected (expired/revoked server-side): mint a fresh one once.
    if ((res.status === 403 || res.status === 409) && t) {
      tickets.delete(accessToken);
      ({ t, error } = await ensureTicket(accessToken, proxyOptions));
      if (error) return error;
      transformedBody.runId = t?.runId || transformedBody.runId;
      if (t) t.calls++;
      res = await send(t);
    }
    const headers = { "Content-Type": "application/json" };
    if (!res.ok || !res.body) {
      const text = await res.text().catch(() => "");
      let msg = text.slice(0, 300) || `HTTP ${res.status}`;
      try {
        const j = JSON.parse(text);
        msg = j?.errorCode === "promo_overflow_decision"
          ? "Perch free promo limit reached; continuing would bill your paid Perch plan. Pick another model."
          : j?.error || msg;
      } catch { /* plain text */ }
      return { ...jsonError(res.status, `[perch] ${msg}`), transformedBody };
    }
    return {
      response: new Response(perchToOpenAIStream(res.body, model), {
        status: 200,
        headers: { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" },
      }),
      url: CALL_URL,
      headers,
      transformedBody,
    };
  }
}
