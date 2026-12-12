import { beforeEach, describe, expect, it, vi } from "vitest";
import { probeStreamingResponseForEmptyTurn } from "../../open-sse/utils/emptyTurnRetry.js";

const db = vi.hoisted(() => ({
  getProviderConnections: vi.fn(),
  updateProviderConnection: vi.fn(),
}));
vi.mock("@/lib/localDb", () => db);
vi.mock("@/lib/network/connectionProxy", () => ({
  pickProxyPoolId: vi.fn(),
  resolveConnectionProxyConfig: vi.fn(),
}));
vi.mock("@/sse/utils/logger.js", () => ({ debug: vi.fn(), info: vi.fn(), warn: vi.fn() }));

const { markAccountUnavailable } = await import("../../src/sse/services/auth.js");

const SSE_HEADERS = { "content-type": "text/event-stream" };
const sse = (...frames) =>
  new Response(frames.map((f) => `data: ${JSON.stringify(f)}\n\n`).join(""), { headers: SSE_HEADERS });

beforeEach(() => {
  vi.clearAllMocks();
  vi.spyOn(console, "error").mockImplementation(() => {});
  db.getProviderConnections.mockResolvedValue([{ id: "cc-account", backoffLevel: 0 }]);
});

describe("empty-turn 502 must not lock the account", () => {
  it("does not cool down the connection when the stream closes with zero usable content", async () => {
    const probe = await probeStreamingResponseForEmptyTurn(
      sse({ type: "message_start", message: {} }, { type: "message_stop" }),
    );
    expect(probe.empty).toBe(true);

    const result = await markAccountUnavailable("cc-account", 502, probe.reason, "cc", "claude-sonnet-5-5");
    expect(result).toEqual({ shouldFallback: true, cooldownMs: 0 });
    expect(db.updateProviderConnection).not.toHaveBeenCalled();
  });

  it("does not cool down when the upstream returns an empty stream", async () => {
    const probe = await probeStreamingResponseForEmptyTurn(new Response("", { headers: SSE_HEADERS }));
    expect(probe.empty).toBe(true);

    const result = await markAccountUnavailable("cc-account", 502, probe.reason, "cc", "claude-sonnet-5-5");
    expect(result.cooldownMs).toBe(0);
    expect(db.updateProviderConnection).not.toHaveBeenCalled();
  });

  it("still locks the account for an ordinary 502", async () => {
    const result = await markAccountUnavailable("cc-account", 502, "Bad gateway", "cc", "claude-sonnet-5-5");
    expect(result.shouldFallback).toBe(true);
    expect(result.cooldownMs).toBeGreaterThan(0);
    expect(db.updateProviderConnection).toHaveBeenCalledTimes(1);
  });
});
