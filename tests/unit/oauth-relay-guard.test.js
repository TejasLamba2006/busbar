import { describe, it, expect, vi } from "vitest";
import { proxy } from "../../src/dashboardGuard.js";

const request = (method, origin, extra = {}) => {
  const url = "http://127.0.0.1:20128/api/oauth/relay";
  return { method, url, nextUrl: new URL(url), cookies: { get: () => undefined }, headers: new Headers({ host: "127.0.0.1:20128", origin, "x-9r-real-ip": "127.0.0.1", ...extra }) };
};

describe("OAuth relay guard", () => {
  it("lets only a local popup write without a dashboard cookie, and nobody read", async () => {
    vi.stubEnv("NODE_ENV", "development"); // no custom-server here, so the Host names the peer
    expect((await proxy(request("POST", "http://127.0.0.1:20128"))).status).toBe(200);
    expect((await proxy(request("GET", "http://127.0.0.1:20128"))).status).toBe(401);
    expect((await proxy(request("POST", "https://evil.example"))).status).toBe(401);
    expect((await proxy(request("POST", "http://127.0.0.1:20128", { "x-9r-via-proxy": "1" }))).status).toBe(401);
  });
});
