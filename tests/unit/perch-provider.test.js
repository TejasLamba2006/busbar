import { describe, it, expect, vi } from "vitest";
import { readFileSync } from "node:fs";
import { PROVIDERS, PROVIDER_OAUTH } from "open-sse/providers/index.js";
import { getModelUpstreamId, getProviderModels } from "open-sse/config/providerModels.js";
import { getExecutor } from "open-sse/executors/index.js";
import { buildPerchBody, perchToOpenAIStream, PerchExecutor } from "open-sse/executors/perch.js";

const sse = (events) => new ReadableStream({
  start(c) {
    const enc = new TextEncoder();
    for (const e of events) c.enqueue(enc.encode(`data: ${JSON.stringify(e)}\n\n`));
    c.close();
  },
});
const readChunks = async (stream) => {
  const text = await new Response(stream).text();
  return text.split("\n\n").filter(Boolean).map((l) => l.slice(6)).filter((l) => l !== "[DONE]").map((l) => JSON.parse(l));
};

describe("perch provider", () => {
  it("OAuth modal sends Perch to a 127.0.0.1 loopback redirect (only kind Perch's Supabase allows)", () => {
    const src = readFileSync(new URL("../../src/shared/components/OAuthModal.js", import.meta.url), "utf8");
    expect(src).toMatch(/provider === "perch"\)\s*\{[\s\S]{0,500}redirectUri = "http:\/\/127\.0\.0\.1:\d+\/callback"/);
  });

  it("exchanges the PKCE code via Perch's /data-edge proxy, not the Supabase project", async () => {
    const calls = [];
    const fetchMock = vi.fn(async (url, init) => {
      calls.push([String(url), init]);
      if (String(url).endsWith("/cli-auth/config")) {
        return Response.json({ ok: true, appUrl: "https://app.perchai.app", supabaseUrl: "https://proj.supabase.co", supabaseAnonKey: "sb_publishable_test", providers: ["google"] });
      }
      return Response.json({ access_token: "AT", refresh_token: "RT", expires_in: 3600, user: { id: "u1", email: "a@b.c" } });
    });
    vi.stubGlobal("fetch", fetchMock);
    try {
      const { default: perch } = await import("../../src/lib/oauth/providers/perch.js");
      const config = await perch.prepareConfig(perch.config);
      expect(perch.buildAuthUrl(config, "http://127.0.0.1:53123/callback", "s", "CH")).toMatch(/^https:\/\/proj\.supabase\.co\/auth\/v1\/authorize\?/);
      const tokens = await perch.exchangeToken(config, "http://127.0.0.1:53123/callback?code=abcdefabcdefabcdefabcdef", null, "VER");
      const [url, init] = calls.at(-1);
      expect(url).toBe("https://app.perchai.app/data-edge/auth/v1/token?grant_type=pkce");
      expect(init.headers.apikey).toBe("sb_publishable_test");
      expect(JSON.parse(init.body)).toEqual({ auth_code: "abcdefabcdefabcdefabcdef", code_verifier: "VER" });
      expect(perch.mapTokens(tokens).providerSpecificData.supabaseUrl).toBe("https://app.perchai.app/data-edge");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("is registered with oauth config, models and executor", () => {
    expect(PROVIDERS.perch).toBeTruthy();
    expect(PROVIDER_OAUTH.perch.configUrl).toMatch(/cli-auth\/config$/);
    expect(getProviderModels("perch").length).toBeGreaterThan(30);
    expect(getModelUpstreamId("perch", "claude-opus-5.5")).toBe("anthropic-claude-opus-5-5");
    expect(getExecutor("perch")).toBeInstanceOf(PerchExecutor);
  });

  it("wraps an OpenAI body in the model-call envelope", () => {
    const b = buildPerchBody({ messages: [{ role: "user", content: "hi" }], max_tokens: 50, temperature: 0.2, tool_choice: "auto", tools: [{ type: "function", function: { name: "f" } }] }, "anthropic-claude-opus-5-5", "run-1");
    expect(b).toMatchObject({ runId: "run-1", lane: "chat", clientSurface: "cli", strictManual: true, manualModelOptionId: "anthropic-claude-opus-5-5" });
    expect(b.request).toEqual({ messages: [{ role: "user", content: "hi" }], tools: [{ type: "function", function: { name: "f" } }], maxOutputTokens: 50, temperature: 0.2, toolChoice: "auto" });
    expect(buildPerchBody({ messages: [] }, null).manualModelOptionId).toBeUndefined();
  });

  it("converts text, reasoning, cumulative tool snapshots and usage to OpenAI chunks", async () => {
    const chunks = await readChunks(perchToOpenAIStream(sse([
      { type: "reasoning_delta", text: "think" },
      { type: "answer_delta", text: "Hel" },
      { type: "answer_delta", text: "lo" },
      { type: "tool_call_delta", toolCalls: [{ id: "t1", name: "read", arguments: '{"pa' }] },
      { type: "tool_call_delta", toolCalls: [{ id: "t1", name: "read", arguments: '{"path":"a"}' }] },
      { type: "done", ok: true, toolCalls: [{ id: "t1", name: "read", arguments: '{"path":"a"}' }], usage: { inputTokens: 10, outputTokens: 4 } },
    ]), "claude-opus-5.5"));
    const deltas = chunks.map((c) => c.choices[0].delta);
    expect(deltas.map((d) => d.content).filter(Boolean).join("")).toBe("Hello");
    expect(deltas.find((d) => d.reasoning_content).reasoning_content).toBe("think");
    const args = deltas.flatMap((d) => d.tool_calls || []).map((t) => t.function.arguments).join("");
    expect(args).toBe('{"path":"a"}');
    const last = chunks.at(-1);
    expect(last.choices[0].finish_reason).toBe("tool_calls");
    expect(last.usage).toEqual({ prompt_tokens: 10, completion_tokens: 4, total_tokens: 14 });
  });

  it("maps the promo slot and the free Starter hy4 model", () => {
    expect(getModelUpstreamId("perch", "promo-model")).toBe("promo-model");
    expect(getModelUpstreamId("perch", "hy4-flash-starter")).toBe("opencode-hy4-flash-free");
    expect(buildPerchBody({ messages: [] }, "promo-model").promoOverflowAccepted).toBeUndefined();
  });

  it("does not auto-accept paid overflow when the free promo is spent", async () => {
    const text = await new Response(perchToOpenAIStream(sse([{ type: "done", ok: false, errorCode: "promo_overflow_decision", error: "x" }]), "promo-model")).text();
    expect(text).toContain("free promo limit reached");
  });

  it("surfaces a failed done event as an error chunk", async () => {
    const text = await new Response(perchToOpenAIStream(sse([{ type: "done", ok: false, error: "plan_model_blocked" }]), "m")).text();
    expect(text).toContain("plan_model_blocked");
    expect(text).toContain("[DONE]");
  });
});
