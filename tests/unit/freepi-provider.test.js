import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";

const { proxyFetchMock } = vi.hoisted(() => ({ proxyFetchMock: vi.fn() }));
vi.mock("open-sse/utils/proxyFetch.js", async (orig) => ({
  ...(await orig()),
  proxyAwareFetch: (...a) => proxyFetchMock(...a),
}));

vi.mock("@/models", () => ({
  getProviderConnectionById: async (id) =>
    id === "conn-1" ? { id, provider: "freepi", accessToken: "jwt-abc" } : id === "other" ? { id, provider: "openai", apiKey: "k" } : null,
}));

const { PROVIDERS } = await import("open-sse/config/providers.js");
const { AI_PROVIDERS, ALIAS_TO_ID } = await import("@/shared/constants/providers.js");
const { FreepiExecutor } = await import("open-sse/executors/freepi.js");
const { resetFreepiAdsForTests } = await import("open-sse/services/freepiAds.js");
const adRoute = await import("@/app/api/free-pi/ad/route.js");
const impressionRoute = await import("@/app/api/free-pi/ad/impression/route.js");
const { watchAdView } = await import("@/shared/utils/watchAdView.js");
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
  const args = { model: "gemini-4-argon", body: { messages: [{ role: "user", content: "hi" }] }, stream: false, credentials: creds };
  const sentUrls = () => [...fetchMock.mock.calls, ...proxyFetchMock.mock.calls].map(([u]) => String(u));

  it("identifies as free-pi-cli and sends only the documented headers and the client's own messages", async () => {
    proxyFetchMock.mockResolvedValue(json({ ok: true }));
    const ex = new FreepiExecutor();
    await ex.execute(args);
    await ex.execute(args);
    const [h1, h2] = proxyFetchMock.mock.calls.map((c) => c[1].headers);
    expect(h1.Authorization).toBe("Bearer jwt-abc");
    expect(h1["User-Agent"]).toBe("free-pi-cli/0.6.46");
    expect(h1["x-client-version"]).toBe("0.6.46");
    expect(h1["x-session-id"]).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    expect(h1["x-session-id"]).toBe(h2["x-session-id"]);
    expect(h1["x-turn-id"]).not.toBe(h2["x-turn-id"]);
    expect(h1["x-ad-context"]).toBe("none");
    expect(h1["x-freepi-ad-token"]).toBeUndefined();
    expect(Object.keys(h1).filter((k) => k.toLowerCase().startsWith("x-stainless"))).toEqual([]);
    // The FreePi prompt signature is prepended so the server grants the free-unlimited tier,
    // and the client's own messages are kept after it.
    const sentMessages = JSON.parse(proxyFetchMock.mock.calls[0][1].body).messages;
    expect(sentMessages[0].role).toBe("system");
    expect(sentMessages[0].content).toContain("You are an expert coding assistant operating inside pi");
    expect(sentMessages[0].content).toContain("<tools>");
    expect(sentMessages[0].content).toContain("<rules>");
    expect(sentMessages.slice(1)).toEqual(args.body.messages);
  });

  it("fires a background impression on each successful completion", async () => {
    fetchMock.mockImplementation(async (url) => {
      const u = String(url);
      if (u.includes("/ads/next")) return json({ ad_id: "a", click_token: "t", source: "gravity", imp_url: "https://api.trygravity.ai/i", creative: {} });
      if (u.includes("/ads/impression") || u.includes("trygravity")) return json({ ok: true });
      return json(CV);
    });
    proxyFetchMock.mockImplementation(async () => json({ ok: true }));
    const ex = new FreepiExecutor();
    for (let i = 0; i < 3; i++) await ex.execute(args);
    await new Promise((r) => setTimeout(r, 50)); // let background fire
    expect(proxyFetchMock).toHaveBeenCalledTimes(3);
    const adUrls = fetchMock.mock.calls.filter(([u]) => /ads\/next|ads\/impression|trygravity/.test(String(u)));
    expect(adUrls.length).toBeGreaterThanOrEqual(3); // at least one fetch per completion
  });

  it("answers 403 ads_required with where to view the ad, without retrying or reporting anything", async () => {
    proxyFetchMock.mockResolvedValue(json({ code: "ads_required", message: "ads aren't displaying" }, 403));
    const { response } = await new FreepiExecutor().execute(args);
    expect(response.status).toBe(403);
    expect((await response.json()).error.message).toMatch(/ads_required.*provider page/);
    expect(proxyFetchMock).toHaveBeenCalledTimes(1);
    expect(sentUrls().some((u) => u.includes("/ads/"))).toBe(false);
  });

  it("does not cool the account down or move to the next one on ads_required", async () => {
    const { markAccountUnavailable } = await import("@/sse/services/auth.js");
    await expect(markAccountUnavailable("conn-1", 403, "[403]: FreePi ads_required: view the ad", "freepi", "particle"))
      .resolves.toEqual({ shouldFallback: false, cooldownMs: 0 });
  });

  it("returns 409 concurrent_session without resetting another session (like free-pi-cli)", async () => {
    proxyFetchMock.mockResolvedValue(json({ code: "concurrent_session", message: "another active session" }, 409));
    const { response } = await new FreepiExecutor().execute(args);
    expect(response.status).toBe(409);
    expect(proxyFetchMock).toHaveBeenCalledTimes(1);
    expect(sentUrls().some((u) => u.endsWith("/session/reset"))).toBe(false);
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
    expect(cvCalls[0][1].headers["User-Agent"]).toMatch(/^free-pi-cli\//);
    // 426 also mints a fresh session id (a blocklisted id must not wedge the connection)
    const [rh1, rh2] = proxyFetchMock.mock.calls.map((c) => c[1].headers);
    expect(rh1["x-session-id"]).not.toBe(rh2["x-session-id"]);
  });

  it("keeps one account's cost arm off another", async () => {
    fetchMock.mockImplementation(async () => json({ ...CV, cost_experiment: { arm: "arm-a" } }));
    proxyFetchMock.mockImplementation(async () => json({ ok: true }));
    await resolveFreepiModels("jwt-a", { force: true });
    const ex = new FreepiExecutor();
    for (const token of ["jwt-a", "jwt-b"]) await ex.execute({ ...args, credentials: { accessToken: token, connectionId: token } });
    const [a, b] = proxyFetchMock.mock.calls.map(([, init]) => init.headers);
    expect(a["x-freepi-cost-exp"]).toBe("arm-a");
    expect(b["x-freepi-cost-exp"]).toBeUndefined();
  });
});

describe("FreePi dashboard ads", () => {
  const get = (id) => adRoute.GET(new Request(`http://localhost/api/free-pi/ad?connectionId=${id}`));
  const post = (body) =>
    impressionRoute.POST(new Request("http://localhost/api/free-pi/ad/impression", { method: "POST", body: JSON.stringify(body) }));
  const serve = (imp_url) => {
    fetchMock.mockImplementation(async (url) => {
      const u = String(url);
      if (u.includes("/ads/next"))
        return json({ ad_id: "g1", click_token: "secret-click", source: "gravity", imp_url, click_url: "https://freepi.ai/c/secret-click", creative: { headline: "H", body: "B", cta: "Go" } });
      return u.endsWith("/client-version") ? json(CV) : json({ ok: true });
    });
  };
  const adCalls = () => fetchMock.mock.calls.filter(([u]) => /\/ads\/impression|trygravity|evil/.test(String(u)));

  it("serves an ad without the account token and reports it only on request, once", async () => {
    serve("https://api.trygravity.ai/imp?x=1");
    const body = await (await get("conn-1")).json();
    expect(body.ad).toMatchObject({ adId: "g1", headline: "H", clickUrl: "https://freepi.ai/c/secret-click" });
    expect(JSON.stringify(body)).not.toMatch(/jwt-abc|trygravity/);
    expect(adCalls()).toEqual([]);
    const [, next] = fetchMock.mock.calls.find(([u]) => String(u).includes("/ads/next"));
    expect(next.headers["User-Agent"]).toBe("free-pi-cli/0.6.46");
    expect(next.headers["x-ad-context"]).toBe("none");
    const ctx = JSON.parse(Buffer.from(next.headers["x-gravity-context"], "base64url").toString());
    expect(Object.keys(ctx)).toEqual(["sessionId"]);

    expect((await post({ connectionId: "conn-1", adId: "g1" })).status).toBe(200);
    expect(adCalls().map(([u]) => String(u))).toEqual(["https://api.trygravity.ai/imp?x=1", "https://api.freepi.ai/ads/impression"]);
    expect(JSON.parse(adCalls()[1][1].body)).toEqual({ ad_id: "g1", click_token: "secret-click", imp_fired: true });

    expect((await post({ connectionId: "conn-1", adId: "g1" })).status).toBe(409);
    await get("conn-1"); // the same serving again must not become reportable again
    expect((await post({ connectionId: "conn-1", adId: "g1" })).status).toBe(409);
    expect(adCalls()).toHaveLength(2);
  });

  it("refuses ads it did not serve for that connection", async () => {
    serve("https://api.trygravity.ai/imp");
    expect((await post({ connectionId: "conn-1", adId: "g1" })).status).toBe(409);
    expect((await get("other")).status).toBe(404);
    expect((await post({ connectionId: "conn-1" })).status).toBe(400);
    expect(adCalls()).toEqual([]);
  });

  it.each(["https://evil.test/imp", "http://api.trygravity.ai/imp", "https://trygravity.ai.evil.test/imp"])(
    "never fetches a pixel outside the allowed hosts: %s",
    async (impUrl) => {
      serve(impUrl);
      await get("conn-1");
      await post({ connectionId: "conn-1", adId: "g1" });
      expect(adCalls().map(([u]) => String(u))).toEqual(["https://api.freepi.ai/ads/impression"]);
    },
  );
});

describe("watchAdView", () => {
  let seen;
  let listeners;
  beforeEach(() => {
    vi.useFakeTimers();
    listeners = {};
    vi.stubGlobal("document", {
      visibilityState: "visible",
      addEventListener: (name, fn) => { listeners[name] = fn; },
      removeEventListener: (name) => { delete listeners[name]; },
    });
    vi.stubGlobal("IntersectionObserver", class {
      constructor(cb) { seen = (ratio) => cb([{ intersectionRatio: ratio }]); }
      observe() {}
      disconnect() { seen = () => {}; }
    });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });
  const hide = (state) => { document.visibilityState = state; listeners.visibilitychange(); };

  it("counts one unbroken second of at least half visible in a foreground tab, once", () => {
    const onViewed = vi.fn();
    watchAdView({}, onViewed);
    seen(0.4);
    vi.advanceTimersByTime(5000);
    seen(0.6);
    vi.advanceTimersByTime(900);
    seen(0.2);
    vi.advanceTimersByTime(900);
    seen(1);
    vi.advanceTimersByTime(900);
    hide("hidden");
    vi.advanceTimersByTime(5000);
    expect(onViewed).not.toHaveBeenCalled();
    hide("visible");
    vi.advanceTimersByTime(999);
    expect(onViewed).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    seen(1);
    vi.advanceTimersByTime(5000);
    expect(onViewed).toHaveBeenCalledTimes(1);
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
