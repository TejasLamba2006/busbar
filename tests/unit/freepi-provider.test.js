import { describe, it, expect, vi, beforeEach } from "vitest";

const { proxyFetchMock } = vi.hoisted(() => ({ proxyFetchMock: vi.fn() }));
vi.mock("open-sse/utils/proxyFetch.js", async (orig) => ({
  ...(await orig()),
  proxyAwareFetch: (...a) => proxyFetchMock(...a),
}));

const { PROVIDERS } = await import("open-sse/config/providers.js");
const { AI_PROVIDERS, ALIAS_TO_ID } = await import("@/shared/constants/providers.js");
const { FreepiExecutor, resetFreepiAdsForTests } = await import("open-sse/executors/freepi.js");
const { resolveFreepiModels, getCachedFreepiVersion, resetFreepiCacheForTests } = await import(
  "open-sse/services/freepiModels.js"
);
const registry = (await import("open-sse/providers/registry/freepi.js")).default;

const CV = {
  min: "0.4.10",
  latest: "0.6.46",
  models: [
    { id: "gemini-4-argon", name: "Gemini 4 Argon · premium" },
    { id: "deepseek-v4-flash", name: "DeepSeek V4 Flash · 1x usage" },
  ],
};
const json = (body, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

let fetchMock;
beforeEach(() => {
  resetFreepiCacheForTests();
  resetFreepiAdsForTests();
  proxyFetchMock.mockReset();
  fetchMock = vi.fn(async (url) => (String(url).endsWith("/client-version") ? json(CV) : json({ ok: true })));
  vi.stubGlobal("fetch", fetchMock);
});

describe("freepi registry", () => {
  it("is registered with alias fp and the full model list", () => {
    expect(AI_PROVIDERS.freepi).toBeDefined();
    expect(PROVIDERS.freepi).toBeDefined();
    expect(ALIAS_TO_ID.fp).toBe("freepi");
    expect(AI_PROVIDERS.freepi.modelDiscovery).toBe("refresh");
    expect(registry.models.length).toBe(36);
    const ids = registry.models.map((m) => m.id);
    expect(ids).toContain("particle");
    expect(ids).toContain("claude-opus-5.6");
  });
});

describe("resolveFreepiModels", () => {
  it("parses /client-version models and caches the client version", async () => {
    const r = await resolveFreepiModels();
    expect(r.models).toEqual([
      { id: "gemini-4-argon", name: "Gemini 4 Argon" },
      { id: "deepseek-v4-flash", name: "DeepSeek V4 Flash" },
    ]);
    expect(getCachedFreepiVersion()).toBe("0.6.46");
    await resolveFreepiModels();
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("force refresh bypasses the 30-minute cache for the Refresh models button", async () => {
    await resolveFreepiModels();
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const fresh = { ...CV, models: [...CV.models, { id: "new-model", name: "New Model" }] };
    fetchMock.mockResolvedValueOnce(json(fresh));
    const r = await resolveFreepiModels(null, { force: true });
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(r.models.map((m) => m.id)).toContain("new-model");
  });

  it("sends the token and x-freepi-cost-exp on /client-version like free-pi-cli", async () => {
    await resolveFreepiModels("jwt-abc");
    const [url, init] = fetchMock.mock.calls[0];
    expect(String(url)).toBe("https://api.freepi.ai/client-version");
    expect(init.headers.Authorization).toBe("Bearer jwt-abc");
    expect(init.headers["x-freepi-cost-exp"]).toBe("1");
    expect(init.redirect).toBe("error");
  });
});

describe("FreepiExecutor", () => {
  const creds = { accessToken: "jwt-abc", connectionId: "conn-1" };
  const args = { model: "gemini-4-argon", body: { messages: [] }, stream: false, credentials: creds };

  it("injects bearer, client version, and a stable session id", async () => {
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    const ex = new FreepiExecutor();
    await ex.execute(args);
    await ex.execute(args);
    const [h1, h2] = proxyFetchMock.mock.calls.map((c) => c[1].headers);
    expect(h1.Authorization).toBe("Bearer jwt-abc");
    expect(h1["x-client-version"]).toBe("0.6.46");
    expect(h1["x-session-id"]).toMatch(/^[0-9a-f-]{36}$/);
    expect(h1["x-session-id"]).toBe(h2["x-session-id"]);
    // Same identity headers pi-ai 1.12.0 / OpenAI SDK 7.59.0 send for
    // free-pi-cli (so FreePi does not classify busbar as a separate app).
    expect(h1["User-Agent"]).toMatch(/^pi\/1\.12\.0 \([^;]+; node\/[^;]+; [^)]+\)$/);
    expect(h1["x-stainless-lang"]).toBe("js");
    expect(h1["x-stainless-package-version"]).toBe("7.59.0");
    expect(h1["x-stainless-runtime"]).toBe("node");
    expect(h1.Accept).toBe("application/json");
    expect(h1["session_id"]).toBeUndefined();
    expect(h1["x-client-request-id"]).toBeUndefined();
  });

  it("sends a fresh x-turn-id per turn and the ad token once", async () => {
    let adCount = 0;
    fetchMock.mockImplementation(async (url) => {
      const u = String(url);
      if (u.includes("/ads/next")) {
        adCount += 1;
        return json({ ad_id: `a${adCount}`, click_token: `tok-${adCount}`, source: "own" });
      }
      return u.endsWith("/client-version") ? json(CV) : json({});
    });
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    const ex = new FreepiExecutor();
    await ex.execute(args);
    await ex.execute(args);
    const [h1, h2] = proxyFetchMock.mock.calls.map((c) => c[1].headers);
    expect(h1["x-turn-id"]).toMatch(/^[0-9a-f-]{36}$/);
    expect(h2["x-turn-id"]).toMatch(/^[0-9a-f-]{36}$/);
    expect(h1["x-turn-id"]).not.toBe(h2["x-turn-id"]);
    expect(h1["x-freepi-tool-errors"]).toBe("v1:");
    expect(h1["x-freepi-ad-token"]).toBe("tok-1");
    expect(h2["x-freepi-ad-token"]).toBe("tok-2");
    // the ad request carries the same turn id as the completion
    const adCalls = fetchMock.mock.calls.filter(([u]) => String(u).includes("/ads/next"));
    expect(adCalls[0][1].headers["x-turn-id"]).toBe(h1["x-turn-id"]);
    expect(adCalls[1][1].headers["x-turn-id"]).toBe(h2["x-turn-id"]);
  });

  it("prepends the official pi system signature so FreePi grants the free-unlimited tier", async () => {
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    const ex = new FreepiExecutor();
    await ex.execute({
      model: "deepseek-v4.1-flash",
      body: { messages: [{ role: "system", content: "You are a helpful assistant." }, { role: "user", content: "hi" }] },
      stream: false,
      credentials: { accessToken: "tok", connectionId: "conn-sig" },
    });
    const sent = JSON.parse(proxyFetchMock.mock.calls[0][1].body);
    expect(sent.messages[0].role).toBe("system");
    expect(sent.messages[0].content).toContain("You are an expert coding assistant operating inside pi");
    expect(sent.messages[0].content).toContain("<tools>");
    expect(sent.messages[0].content).toContain("<rules>");
    // the client's own messages are kept after the signature, not replaced
    expect(sent.messages.some((m) => m.content === "You are a helpful assistant.")).toBe(true);

    // a prompt that already carries the signature is not duplicated
    proxyFetchMock.mockClear();
    await ex.execute({
      model: "deepseek-v4.1-flash",
      body: { messages: [{ role: "system", content: sent.messages[0].content }, { role: "user", content: "hi" }] },
      stream: false,
      credentials: { accessToken: "tok", connectionId: "conn-sig" },
    });
    const again = JSON.parse(proxyFetchMock.mock.calls[0][1].body);
    expect(again.messages.filter((m) => m.role === "system")).toHaveLength(1);
  });

  it("returns 409 concurrent_session without resetting another session (like free-pi-cli)", async () => {
    proxyFetchMock.mockResolvedValue(json({ code: "concurrent_session", message: "another active session" }, 409));
    const { response } = await new FreepiExecutor().execute(args);
    expect(response.status).toBe(409);
    expect(proxyFetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls.some(([u]) => String(u).endsWith("/session/reset"))).toBe(false);
  });

  it("requests one banner ad per turn with free-pi-cli's device headers", async () => {
    const calls = [];
    let n = 0;
    fetchMock.mockImplementation(async (url, init) => {
      const u = String(url);
      calls.push([u, init?.method || "GET", init?.headers]);
      if (u.includes("/ads/next")) {
        n += 1;
        return json({ ad_id: `a${n}`, click_token: `t${n}`, source: "own" });
      }
      if (u.endsWith("/client-version")) return json(CV);
      return json({ ok: true });
    });
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    const ex = new FreepiExecutor();
    await ex.execute(args);
    await ex.execute(args);
    const ads = calls.filter(([u]) => u.includes("/ads/"));
    expect(ads.map(([u, m]) => `${m} ${u.replace("https://api.freepi.ai", "")}`)).toEqual([
      "GET /ads/next?slot=banner",
      "POST /ads/impression",
      "GET /ads/next?slot=banner",
      "POST /ads/impression",
    ]);
    const h = ads[0][2];
    expect(h.Authorization).toBe("Bearer jwt-abc");
    expect(h["x-session-id"]).toMatch(/^[0-9a-f-]{36}$/);
    expect(h["x-client-version"]).toBe("0.6.46");
    expect(h["x-client-os"]).toBe(process.platform);
    expect(h["x-client-arch"]).toBeTruthy();
    expect(h["x-ad-layout"]).toBe("2");
    expect(h["x-ad-trigger"]).toBe("user_message");
    expect(h["x-client-timezone"]).toBeTruthy();
    const ctx = JSON.parse(Buffer.from(h["x-gravity-context"], "base64url").toString());
    expect(ctx.sessionId).toMatch(/^gr_sess_/);
    expect(ctx.user.gruid).toMatch(/^gruid_/);
    // impression requests do not carry /ads/next-only headers
    expect(ads[1][2]["x-client-os"]).toBeUndefined();
    expect(ads[1][2]["x-gravity-context"]).toBeUndefined();
  });

  it("requests an inline ad every 5th turn and nothing on the others", async () => {
    const slots = [];
    fetchMock.mockImplementation(async (url) => {
      const u = String(url);
      if (u.includes("/ads/next")) {
        slots.push(new URL(u).searchParams.get("slot"));
        return json({}, 204);
      }
      return u.endsWith("/client-version") ? json(CV) : json({});
    });
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    const ex = new FreepiExecutor();
    for (let i = 0; i < 5; i++) await ex.execute(args);
    expect(slots).toEqual(["banner", "banner", "banner", "banner", "banner", "inline"]);
    expect(slots.filter((s) => s === "inline")).toHaveLength(1);
    expect(slots.filter((s) => s === "banner")).toHaveLength(5);
  });

  it("re-pings ads and retries once on 403 ads_required", async () => {
    const urls = [];
    fetchMock.mockImplementation(async (url) => {
      urls.push(String(url));
      return String(url).endsWith("/client-version") ? json(CV) : json({}, 204);
    });
    proxyFetchMock
      .mockResolvedValueOnce(json({ code: "ads_required", message: "ads aren't displaying" }, 403))
      .mockResolvedValueOnce(json({ ok: true }));
    const { response } = await new FreepiExecutor().execute(args);
    expect(response.status).toBe(200);
    expect(proxyFetchMock).toHaveBeenCalledTimes(2);
    // preflight banner + forced banner and inline
    expect(urls.filter((u) => u.includes("/ads/next")).length).toBe(3);
  });

  it("refreshes /client-version and retries once on 426", async () => {
    proxyFetchMock
      .mockResolvedValueOnce(json({ code: "upgrade_required" }, 426))
      .mockResolvedValueOnce(json({ ok: true }));
    const { response } = await new FreepiExecutor().execute(args);
    expect(response.status).toBe(200);
    expect(proxyFetchMock).toHaveBeenCalledTimes(2);
    const cvCalls = fetchMock.mock.calls.filter(([u]) => String(u).endsWith("/client-version"));
    expect(cvCalls.length).toBe(2);
  });
});

describe("FreepiExecutor ads details", () => {
  const b64 = (o) => Buffer.from(JSON.stringify(o)).toString("base64url");
  const jwt = `h.${b64({ sub: "user-1" })}.s`;
  const creds = { accessToken: jwt, connectionId: "conn-2" };
  const args = { model: "m", body: { messages: [] }, stream: false, credentials: creds };

  it("sends x-gravity-context with sha256(sub) userId and dedupes impressions by click_token", async () => {
    const calls = [];
    fetchMock.mockImplementation(async (url, init) => {
      const u = String(url);
      calls.push([u, init]);
      if (u.includes("/ads/next")) return json({ ad_id: "a", click_token: "same", source: "own" });
      return u.endsWith("/client-version") ? json(CV) : json({});
    });
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    const ex = new FreepiExecutor();
    await ex.execute(args);
    const next = calls.find(([u]) => u.includes("slot=banner"));
    const ctx = JSON.parse(Buffer.from(next[1].headers["x-gravity-context"], "base64url").toString());
    const { createHash } = await import("node:crypto");
    expect(ctx.user.id).toBe(createHash("sha256").update("user-1").digest("hex"));
    // one banner impression on the first turn
    expect(calls.filter(([u]) => u.endsWith("/ads/impression")).length).toBe(1);
    // forced refresh clears dedupe, so banner and inline post again
    proxyFetchMock
      .mockResolvedValueOnce(json({ code: "ads_required" }, 403))
      .mockResolvedValueOnce(json({ ok: true }));
    await ex.execute(args);
    expect(calls.filter(([u]) => u.endsWith("/ads/impression")).length).toBe(3);
  });

  it("does not re-post an unchanged click_token for a slot", async () => {
    const calls = [];
    fetchMock.mockImplementation(async (url) => {
      const u = String(url);
      calls.push(u);
      if (u.includes("/ads/next")) return json({ ad_id: "a", click_token: "t", source: "own" });
      return u.endsWith("/client-version") ? json(CV) : json({});
    });
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    const ex = new FreepiExecutor();
    await ex.execute(args);
    await ex.execute(args); // turn 2: banner refetched, same token -> no impression
    expect(calls.filter((u) => u.includes("slot=banner")).length).toBe(2);
    expect(calls.filter((u) => u.endsWith("/ads/impression")).length).toBe(1);
  });

  it("does not fire Gravity's impression pixel without a TTY", async () => {
    const calls = [];
    fetchMock.mockImplementation(async (url, init) => {
      const u = String(url);
      calls.push([u, init]);
      if (u.includes("/ads/next"))
        return json({ ad_id: "g1", click_token: "gt", source: "gravity", imp_url: "https://api.trygravity.ai/imp?x=1" });
      return u.endsWith("/client-version") ? json(CV) : json({});
    });
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    await new FreepiExecutor().execute(args);
    expect(calls.some(([u]) => String(u).startsWith("https://api.trygravity.ai"))).toBe(false);
    const imp = calls.find(([u]) => u.endsWith("/ads/impression"));
    expect(JSON.parse(imp[1].body).imp_fired).toBeUndefined();
  });
});

describe("getFreepiUsage", () => {
  it("maps credits and bonus", async () => {
    const { getFreepiUsage } = await import("open-sse/services/usage/freepi.js");
    proxyFetchMock.mockResolvedValue(
      json({ allowance_credits: 15000, remaining_credits_today: 10857, bonus_credits: 2000, bonus_wallet_credits: 0, refill_at: "2026-10-26T00:00:00.000Z", lane: "fast" }),
    );
    const r = await getFreepiUsage("tok");
    expect(r.plan).toBe("FreePi (fast) +2,000 bonus");
    expect(r.quotas["Daily Credits"]).toMatchObject({ total: 15000, remaining: 10857, used: 4143, unit: "credits", resetAt: "2026-10-26T00:00:00.000Z" });
    expect(r.quotas["Bonus Credits"]).toMatchObject({ total: 2000, remaining: 2000, used: 0, unit: "credits" });
  });

  it("falls back to USD fields", async () => {
    const { getFreepiUsage } = await import("open-sse/services/usage/freepi.js");
    proxyFetchMock.mockResolvedValue(json({ cap_usd_today: 1, remaining_usd_today: 0.25 }));
    const r = await getFreepiUsage("tok");
    expect(r.quotas["Daily allowance (USD)"].remainingPercentage).toBe(25);
  });
});

describe("FreepiExecutor per-account and per-message behaviour", () => {
  it("skips the ad on a tool-result follow-up and keeps one account's cost arm off another", async () => {
    const { resetFreepiAdsForTests } = await import("open-sse/executors/freepi.js");
    resetFreepiAdsForTests();
    fetchMock.mockReset();
    proxyFetchMock.mockReset();
    fetchMock.mockImplementation(async (url) =>
      String(url).endsWith("/client-version") ? json({ ...CV, cost_experiment: { arm: "arm-a" } }) : json({}));
    proxyFetchMock.mockImplementation(async () => json({ ok: true }));
    await resolveFreepiModels("jwt-a", { force: true });
    const ex = new FreepiExecutor();
    const run = (token, role) => ex.execute({ model: "particle", body: { messages: [{ role, content: "x" }] }, stream: false, credentials: { accessToken: token, connectionId: token } });
    await run("jwt-a", "tool");
    await run("jwt-b", "user");
    const ads = fetchMock.mock.calls.filter(([u]) => String(u).includes("/ads/next"));
    expect(ads.map(([, init]) => init.headers.Authorization)).toEqual(["Bearer jwt-b"]);
    const [a, b] = proxyFetchMock.mock.calls.map(([, init]) => init.headers);
    expect(a["x-freepi-cost-exp"]).toBe("arm-a");
    expect(b["x-freepi-cost-exp"]).toBeUndefined();
  });
});
