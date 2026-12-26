import { describe, it, expect, vi } from "vitest";
import { readFileSync } from "node:fs";
import { PROVIDERS, PROVIDER_OAUTH, PROVIDER_MODELS } from "open-sse/providers/index.js";
import { getExecutor } from "open-sse/executors/index.js";
import { AgentasticExecutor, buildAgentasticTurnMetadata } from "open-sse/executors/agentastic.js";
import { resolveProviderAlias } from "open-sse/services/model.js";
import { getModelInfoCore } from "open-sse/services/model.js";
import { generatePKCE } from "../../src/lib/oauth/utils/pkce.js";
import { OAUTH_PROVIDERS } from "../../src/shared/constants/providers.js";

const fetchStub = vi.hoisted(() => ({ current: null }));
vi.mock("undici", async (importOriginal) => ({
  ...(await importOriginal()),
  fetch: (...args) => fetchStub.current(...args),
}));

describe("agentastic registry", () => {
  it("registers the responses transport, oauth config and models", () => {
    const cfg = PROVIDERS.agentastic;
    expect(cfg).toBeTruthy();
    expect(cfg.baseUrl).toBe("https://api.agentastic.ai/v1/responses");
    expect(cfg.format).toBe("openai-responses");
    expect(cfg.forceStream).toBe(true);

    const oauth = PROVIDER_OAUTH.agentastic;
    expect(oauth.authorizeUrl).toBe("https://agentastic.com/signup");
    expect(oauth.tokenUrl).toBe("https://api.agentastic.ai/v1/auth/provider/exchange");
    expect(oauth.refreshUrl).toContain("auth.agentastic.ai/auth/v1/token");
    expect(oauth.supabaseAnonKey).toMatch(/^eyJ/);

    expect(PROVIDER_MODELS.ast.some((m) => m.id === "agentastic:particle")).toBe(true);
  });

  it("is listed as an oauth provider for the dashboard", () => {
    expect(OAUTH_PROVIDERS.agentastic).toBeTruthy();
    expect(OAUTH_PROVIDERS.agentastic.name).toMatch(/Agentastic/);
  });

  it("resolves aliases and bare model ids", async () => {
    expect(resolveProviderAlias("ast")).toBe("agentastic");
    expect(resolveProviderAlias("agentastic")).toBe("agentastic");
    await expect(getModelInfoCore("agentastic:particle", {})).resolves.toEqual({
      provider: "agentastic",
      model: "agentastic:particle",
    });
  });

  it("routes the OAuth modal to a 127.0.0.1 loopback callback", () => {
    const src = readFileSync(new URL("../../src/shared/components/OAuthModal.js", import.meta.url), "utf8");
    expect(src).toMatch(/provider === "agentastic"\)\s*\{[\s\S]{0,400}redirectUri = `http:\/\/127\.0\.0\.1:\$\{appPort\}\/callback`/);
  });
});

describe("agentastic oauth provider", () => {
  it("builds the signup URL with a loopback agent_callback and PKCE challenge", async () => {
    const { default: agentastic } = await import("../../src/lib/oauth/providers/agentastic.js");
    const { codeVerifier, codeChallenge } = generatePKCE(agentastic.pkceVerifierBytes);
    expect(codeChallenge).toHaveLength(43);
    expect(codeVerifier).toHaveLength(86);

    const state = "s".repeat(43);
    const authUrl = agentastic.buildAuthUrl(
      agentastic.config,
      "http://127.0.0.1:20128/callback",
      state,
      codeChallenge,
    );
    const url = new URL(authUrl);
    expect(`${url.origin}${url.pathname}`).toBe("https://agentastic.com/signup");
    expect(url.searchParams.get("agent_flow")).toBe("3");
    expect(url.searchParams.get("agent_challenge")).toBe(codeChallenge);
    expect(url.searchParams.get("agent_callback")).toBe(
      `http://127.0.0.1:20128/callback?state=${state}`,
    );
  });

  it("exchanges a pasted one-time code for tokens", async () => {
    const calls = [];
    const fetchMock = vi.fn(async (url, init) => {
      calls.push([String(url), init]);
      return Response.json({
        access_token: "AT",
        refresh_token: "RT",
        expires_in: 60000,
        user: { id: "u1", email: "a@b.c" },
      });
    });
    vi.stubGlobal("fetch", fetchMock);
    fetchStub.current = fetchMock;
    try {
      const { default: agentastic } = await import("../../src/lib/oauth/providers/agentastic.js");
      const tokens = await agentastic.exchangeToken(
        agentastic.config,
        "agentastic:state-uuid:auth-code-uuid",
        null,
        "code-verifier",
      );
      const [url, init] = calls.at(-1);
      expect(url).toBe("https://api.agentastic.ai/v1/auth/provider/exchange");
      expect(init.method).toBe("POST");
      expect(JSON.parse(init.body)).toEqual({
        auth_code: "auth-code-uuid",
        code_verifier: "code-verifier",
      });

      const mapped = agentastic.mapTokens(tokens);
      expect(mapped.accessToken).toBe("AT");
      expect(mapped.refreshToken).toBe("RT");
      expect(mapped.expiresIn).toBe(60000);
      expect(mapped.email).toBe("a@b.c");
    } finally {
      vi.unstubAllGlobals();
      fetchStub.current = null;
    }
  });
});

describe("AgentasticExecutor", () => {
  it("is registered and points at the responses endpoint", () => {
    expect(getExecutor("agentastic")).toBeInstanceOf(AgentasticExecutor);
    expect(new AgentasticExecutor().buildUrl()).toBe("https://api.agentastic.ai/v1/responses");
  });

  it("adds the conversation + turn identity headers required for free coding", () => {
    const executor = new AgentasticExecutor();
    const body = {
      model: "agentastic:particle",
      input: [{ type: "message", role: "user", content: "hi" }],
      reasoning: { effort: "high" },
    };
    const transformed = executor.transformRequest("agentastic:particle", body, true, {
      accessToken: "AT",
      connectionId: "conn-1",
    });
    expect(transformed.stream).toBe(true);
    expect(transformed.store).toBe(false);
    expect(transformed.prompt_cache_key).toBeTruthy();
    expect(transformed.client_metadata.thread_id).toBe(transformed.prompt_cache_key);
    expect(transformed.client_metadata.turn_id).toBeTruthy();

    const headers = executor.buildHeaders({ accessToken: "AT", connectionId: "conn-1" }, true);
    const sessionId = transformed.prompt_cache_key;
    expect(headers.Authorization).toBe("Bearer AT");
    expect(headers["session-id"]).toBe(sessionId);
    expect(headers["thread-id"]).toBe(sessionId);
    expect(headers["x-client-request-id"]).toBe(sessionId);
    expect(headers["x-codex-window-id"]).toBe(`${sessionId}:0`);

    const metadata = JSON.parse(headers["x-codex-turn-metadata"]);
    expect(metadata.session_id).toBe(sessionId);
    expect(metadata.thread_id).toBe(sessionId);
    expect(metadata.turn_id).toBe(transformed.client_metadata.turn_id);
    expect(metadata.model).toBe("agentastic:particle");
    expect(metadata.reasoning_effort).toBe("high");
    expect(headers.originator).toBe("agentastic-tui");
    expect(headers["User-Agent"]).toMatch(/^agentastic-tui\//);
  });

  it("keeps a stable session id for the same connection", () => {
    const first = new AgentasticExecutor();
    const second = new AgentasticExecutor();
    const credentials = { accessToken: "AT", connectionId: "conn-stable" };
    const a = first.transformRequest("agentastic:particle", {
      model: "agentastic:particle",
      input: [{ type: "message", role: "user", content: "hi" }],
    }, true, credentials);
    const b = second.transformRequest("agentastic:particle", {
      model: "agentastic:particle",
      input: [{ type: "message", role: "user", content: "hello again" }],
    }, true, credentials);
    expect(a.prompt_cache_key).toBe(b.prompt_cache_key);
    expect(a.client_metadata.turn_id).not.toBe(b.client_metadata.turn_id);
  });

  it("builds turn metadata including session and turn ids", () => {
    const metadata = buildAgentasticTurnMetadata({
      sessionId: "11111111-1111-4111-8111-111111111111",
      turnId: "22222222-2222-4222-8222-222222222222",
      model: "agentastic:particle",
      reasoningEffort: "medium",
    });
    expect(metadata.session_id).toBe("11111111-1111-4111-8111-111111111111");
    expect(metadata.turn_id).toBe("22222222-2222-4222-8222-222222222222");
    expect(metadata.root_turn_id).toBe("22222222-2222-4222-8222-222222222222");
    expect(metadata.window_id).toBe("11111111-1111-4111-8111-111111111111:0");
    expect(metadata.request_kind).toBe("turn");
  });
});

describe("agentastic token refresh", () => {
  it("refreshes via the Supabase token endpoint with the anon apikey header", async () => {
    const calls = [];
    const fetchMock = vi.fn(async (url, init) => {
      calls.push([String(url), init]);
      return Response.json({
        access_token: "new-at",
        refresh_token: "new-rt",
        expires_in: 60000,
      });
    });
    vi.stubGlobal("fetch", fetchMock);
    fetchStub.current = fetchMock;
    try {
      const { refreshAgentasticToken } = await import("../../open-sse/services/tokenRefresh.js");
      const result = await refreshAgentasticToken("old-rt", null);
      const [url, init] = calls.at(-1);
      expect(url).toBe("https://auth.agentastic.ai/auth/v1/token?grant_type=refresh_token");
      expect(init.headers.apikey).toBe(PROVIDER_OAUTH.agentastic.supabaseAnonKey);
      expect(JSON.parse(init.body)).toEqual({ refresh_token: "old-rt" });
      expect(result).toEqual({ accessToken: "new-at", refreshToken: "new-rt", expiresIn: 60000 });
    } finally {
      vi.unstubAllGlobals();
      fetchStub.current = null;
    }
  });
});

describe("agentastic requests", () => {
  it("forwards the requested reasoning effort and reports the model's own limits", async () => {
    const { applyThinking } = await import("open-sse/translator/concerns/thinkingUnified.js");
    const { getCapabilitiesForModel } = await import("open-sse/providers/capabilities.js");
    const ex = new AgentasticExecutor();
    const translated = applyThinking("openai-responses", "agentastic:opus", { reasoning_effort: "high", input: "hi" }, "agentastic");
    const sent = ex.transformRequest("agentastic:opus", translated, true, { accessToken: "t" });
    expect(sent.reasoning).toEqual({ effort: "high" });
    expect(getCapabilitiesForModel("agentastic", "agentastic:opus")).toMatchObject({ contextWindow: 1000000, maxOutput: 128000 });
  });

  it("sends one User-Agent", () => {
    const headers = new Headers(new AgentasticExecutor().buildHeaders({ accessToken: "t" }));
    expect(headers.get("user-agent")).toBe("agentastic-tui/0.28.1");
  });
});
