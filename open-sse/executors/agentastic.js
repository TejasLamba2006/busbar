import crypto from "node:crypto";
import { BaseExecutor } from "./base.js";
import { PROVIDERS } from "../config/providers.js";
import {
  refreshProviderCredentials,
  shouldRefreshCredentials,
} from "../services/oauthCredentialManager.js";
import { normalizeResponsesInput } from "../translator/formats/responsesApi.js";
import { resolveSessionId } from "../utils/sessionManager.js";

/**
 * AgentasticExecutor — routes completions through api.agentastic.ai's
 * OpenAI Responses endpoint using Agentastic subscription OAuth tokens.
 *
 * Mirrors the Agentastic CLI (0.28.1) request shape:
 *
 *   POST https://api.agentastic.ai/v1/responses
 *   authorization: Bearer <Supabase access token>
 *   originator: agentastic-tui
 *   user-agent: agentastic-tui/0.28.1
 *   session-id / thread-id / x-client-request-id: <conversation uuid>
 *   x-codex-window-id: <conversation uuid>:0
 *   x-codex-turn-metadata: { ...session_id, thread_id, turn_id, ... }
 *   x-codex-exclude / x-codex-exclude-stream-fields / x-codex-beta-features
 *
 * Free-tier models ("free coding") require a conversation AND turn identifier;
 * a request without these headers fails with HTTP 400
 * "Free coding requires a conversation and turn identifier."
 */

const AGENTASTIC_ORIGINATOR = "agentastic-tui";
const AGENTASTIC_INSTALLATION_ID = crypto.randomUUID();

// Fields accepted by Agentastic's Responses API (mirrors the Codex allowlist).
const RESPONSES_API_ALLOWLIST = new Set([
  "model",
  "input",
  "instructions",
  "tools",
  "tool_choice",
  "stream",
  "store",
  "reasoning",
  "include",
  "temperature",
  "top_p",
  "max_output_tokens",
  "parallel_tool_calls",
  "text",
  "metadata",
  "prompt_cache_key",
  "client_metadata",
]);

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

// The API rejects non-uuid conversation ids; deterministically map any client
// session seed to one so repeated turns still share a prompt-cache key.
export function toAgentasticUuid(value) {
  if (typeof value === "string" && UUID_RE.test(value)) return value.toLowerCase();
  const hash = crypto.createHash("sha256").update(String(value ?? crypto.randomUUID())).digest("hex");
  return `${hash.slice(0, 8)}-${hash.slice(8, 12)}-4${hash.slice(13, 16)}-a${hash.slice(17, 20)}-${hash.slice(20, 32)}`;
}

function resolveAgentasticSessionId(credentials, body) {
  const seed = resolveSessionId({
    headers: credentials?.rawHeaders,
    body: {
      prompt_cache_key: body?.prompt_cache_key,
      session_id: body?.session_id,
      conversation_id: body?.conversation_id,
      metadata: body?.metadata,
    },
    connectionId: credentials?.connectionId || credentials?.id,
    scope: "agentastic",
  });
  return toAgentasticUuid(seed);
}

function resolveReasoningEffort(body) {
  const candidates = [body?.reasoning?.effort, body?.reasoning_effort];
  for (const value of candidates) {
    if (typeof value === "string" && value.trim()) return value.trim();
  }
  return null;
}

export function buildAgentasticTurnMetadata({ sessionId, turnId, model, reasoningEffort }) {
  const windowId = `${sessionId}:0`;
  return {
    installation_id: AGENTASTIC_INSTALLATION_ID,
    session_id: sessionId,
    thread_id: sessionId,
    agent_name: "/root",
    turn_id: turnId,
    window_id: windowId,
    window_number: 0,
    request_kind: "turn",
    history_initialization: "new",
    root_turn_id: turnId,
    thread_source: "user",
    turn_trigger: "user",
    turn_started_at_unix_ms: Date.now(),
    analytics_enabled: true,
    ...(model ? { model } : {}),
    ...(reasoningEffort ? { reasoning_effort: reasoningEffort } : {}),
  };
}

export class AgentasticExecutor extends BaseExecutor {
  constructor() {
    super("agentastic", PROVIDERS["agentastic"]);
    this._currentSessionId = null;
    this._currentTurnId = null;
    this._currentMetadata = null;
  }

  buildUrl() {
    return this.config.baseUrl;
  }

  async refreshCredentials(credentials, log, proxyOptions = null) {
    if (!credentials?.refreshToken) return null;
    return refreshProviderCredentials("agentastic", credentials, log, proxyOptions);
  }

  needsRefresh(credentials) {
    return shouldRefreshCredentials("agentastic", credentials);
  }

  transformRequest(model, body, stream, credentials) {
    const sessionId = resolveAgentasticSessionId(credentials, body);
    const turnId = crypto.randomUUID();
    const upstreamModel = body.model || model || "";
    const reasoningEffort = resolveReasoningEffort(body);
    const metadata = buildAgentasticTurnMetadata({
      sessionId,
      turnId,
      model: upstreamModel,
      reasoningEffort,
    });

    this._currentSessionId = sessionId;
    this._currentTurnId = turnId;
    this._currentMetadata = metadata;

    // Normalize any stray Responses input shapes coming from the translator.
    const normalized = normalizeResponsesInput(body.input);
    if (normalized) body.input = normalized;

    if (!Array.isArray(body.input) || body.input.length === 0) {
      if (Array.isArray(body.messages) && body.messages.length > 0) {
        body.input = body.messages.map((message) => ({
          type: "message",
          role: message.role || "user",
          content: typeof message.content === "string"
            ? message.content
            : JSON.stringify(message.content ?? ""),
        }));
      } else if (typeof body.input === "string" && body.input.trim()) {
        body.input = [{ type: "message", role: "user", content: body.input }];
      }
    }
    delete body.messages;

    // The allowlist below drops `reasoning_effort`; the Responses API takes it as `reasoning`.
    if (reasoningEffort && !body.reasoning?.effort) body.reasoning = { ...body.reasoning, effort: reasoningEffort };

    body.stream = true;
    body.store = false;

    if (!body.prompt_cache_key) body.prompt_cache_key = sessionId;

    const windowId = `${sessionId}:0`;
    body.client_metadata = {
      ...(body.client_metadata && typeof body.client_metadata === "object" ? body.client_metadata : {}),
      thread_id: sessionId,
      session_id: sessionId,
      turn_id: turnId,
      root_turn_id: turnId,
      "x-codex-window-id": windowId,
      "x-codex-turn-metadata": JSON.stringify(metadata),
      "x-codex-installation-id": AGENTASTIC_INSTALLATION_ID,
      originator: AGENTASTIC_ORIGINATOR,
    };

    // Drop Chat Completions leftovers that the Responses API rejects.
    delete body.max_tokens;
    delete body.max_completion_tokens;
    delete body.n;
    delete body.seed;
    delete body.top_logprobs;
    delete body.logprobs;
    delete body.frequency_penalty;
    delete body.presence_penalty;
    delete body.logit_bias;
    delete body.user;
    delete body.stream_options;
    delete body.previous_response_id;

    for (const key of Object.keys(body)) {
      if (!RESPONSES_API_ALLOWLIST.has(key)) delete body[key];
    }

    return body;
  }

  buildHeaders(credentials, stream = true) {
    const headers = super.buildHeaders(credentials, stream);

    const staticHeaders = this.config.headers || {};
    for (const [key, value] of Object.entries(staticHeaders)) {
      if (value != null && headers[key] === undefined) headers[key] = value;
    }

    const sessionId = this._currentSessionId || credentials?.connectionId || crypto.randomUUID();
    const turnId = this._currentTurnId || crypto.randomUUID();
    const metadata = this._currentMetadata || buildAgentasticTurnMetadata({ sessionId, turnId });
    const windowId = `${sessionId}:0`;

    headers.originator = AGENTASTIC_ORIGINATOR;
    headers["session-id"] = sessionId;
    headers["thread-id"] = sessionId;
    headers["x-client-request-id"] = sessionId;
    headers["x-codex-window-id"] = windowId;
    headers["x-codex-turn-metadata"] = JSON.stringify(metadata);
    headers["x-codex-installation-id"] = AGENTASTIC_INSTALLATION_ID;
    headers["x-codex-exclude"] = "tools,usage.attribution";
    headers["x-codex-exclude-stream-fields"] = "delta.sequence_number,reasoning.added.encrypted_content";
    headers["x-codex-beta-features"] = "remote_compaction_v2";

    return headers;
  }
}

export default AgentasticExecutor;
