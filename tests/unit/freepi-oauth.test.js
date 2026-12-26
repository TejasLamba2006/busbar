import { describe, it, expect, vi, beforeEach } from "vitest";

const freepi = (await import("@/lib/oauth/providers/freepi.js")).default;
const json = (body, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

describe("freepi browser OAuth2 sign-in (connect flow)", () => {
  let fetchMock;
  beforeEach(() => {
    fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
  });

  it("starts a connect session and returns the https link, confirmation code and poll secret", async () => {
    fetchMock.mockResolvedValue(
      json({
        session_id: "3f1d7a5e-1c2b-4a6f-9d8e-0123456789ab",
        poll_secret: "ps-1",
        token: "tok-1",
        confirm_code: "AB12CD",
        connect_url: "https://freepi.ai/connect?t=tok-1",
        expires_in: 1800,
        interval: 2,
      }),
    );
    const d = await freepi.requestDeviceCode(freepi.config);
    expect(d.device_code).toBe("3f1d7a5e-1c2b-4a6f-9d8e-0123456789ab");
    expect(d.user_code).toBe("AB12CD");
    expect(d.verification_uri).toBe("https://freepi.ai/connect?t=tok-1");
    expect(d.verification_uri_complete).toBe("https://freepi.ai/connect?t=tok-1");
    expect(d.poll_secret).toBe("ps-1");
    expect(d.connect).toBe(true);
    expect(d.interval).toBe(2);
    expect(d.expires_in).toBe(1800);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(freepi.config.connectStartUrl);
    expect(init.headers["x-freepi-signin-exp"]).toBe("1");
    const body = JSON.parse(init.body);
    expect(body.consent_version).toBe(freepi.config.consentVersion);
    expect(body.client.os).toBe(process.platform);
  });

  it("falls back to the GitHub device flow when connect/start fails", async () => {
    fetchMock
      .mockResolvedValueOnce(json({ code: "not_found" }, 404))
      .mockResolvedValueOnce(json({ session_id: "dev-1", user_code: "U1", verification_uri: "https://github.com/login/device", interval: 5, expires_in: 900, poll_secret: "dps" }))
      .mockResolvedValueOnce(json({ ok: true }));
    const d = await freepi.requestDeviceCode(freepi.config);
    expect(d.device_code).toBe("dev-1");
    expect(d.user_code).toBe("U1");
    expect(d.poll_secret).toBe("dps");
    expect(d.connect).toBeUndefined();
    expect(fetchMock.mock.calls[1][0]).toBe(freepi.config.deviceCodeUrl);
    expect(JSON.parse(fetchMock.mock.calls[1][1].body)).toEqual({ poll_secret: true });
    expect(fetchMock.mock.calls[2][0]).toBe(freepi.config.consentUrl);
  });

  it("polls /auth/connect/poll with session id, poll secret and device report", async () => {
    fetchMock.mockResolvedValueOnce(json({ token: "jwt-1", guest_bonus_credits_granted: 0 }));
    const r = await freepi.pollToken(freepi.config, "sess-1", null, { _freepiConnect: true, _freepiPollSecret: "ps-1" });
    expect(r).toEqual({ ok: true, data: { access_token: "jwt-1" } });
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(freepi.config.connectPollUrl);
    const body = JSON.parse(init.body);
    expect(body.session_id).toBe("sess-1");
    expect(body.poll_secret).toBe("ps-1");
    expect(Object.keys(body)).toEqual(expect.arrayContaining(["session_id", "poll_secret"]));
  });

  it("maps connect poll states: pending, slow_down, subtle rate limiting keeps polling", async () => {
    fetchMock.mockResolvedValueOnce(json({ status: "pending", opened: true }));
    expect((await freepi.pollToken(freepi.config, "s", null, { _freepiConnect: true, _freepiPollSecret: "p" })).data.error).toBe("authorization_pending");
    fetchMock.mockResolvedValueOnce(json({ status: "pending", retry_after: 7 }));
    expect((await freepi.pollToken(freepi.config, "s", null, { _freepiConnect: true, _freepiPollSecret: "p" })).data.error).toBe("slow_down");
    fetchMock.mockResolvedValueOnce(json({ code: "upstream_error" }, 503));
    expect((await freepi.pollToken(freepi.config, "s", null, { _freepiConnect: true, _freepiPollSecret: "p" })).data.error).toBe("authorization_pending");
  });

  it("maps terminal connect poll states to fatal errors", async () => {
    fetchMock.mockResolvedValueOnce(json({ code: "denied", message: "cancelled" }, 403));
    let r = await freepi.pollToken(freepi.config, "s", null, { _freepiConnect: true, _freepiPollSecret: "p" });
    expect(r.data).toMatchObject({ error: "access_denied", fatal: true });

    fetchMock.mockResolvedValueOnce(json({ code: "expired" }, 410));
    r = await freepi.pollToken(freepi.config, "s", null, { _freepiConnect: true, _freepiPollSecret: "p" });
    expect(r.data).toMatchObject({ error: "expired_token", fatal: true });

    fetchMock.mockResolvedValueOnce(json({ code: "already_used" }, 409));
    r = await freepi.pollToken(freepi.config, "s", null, { _freepiConnect: true, _freepiPollSecret: "p" });
    expect(r.data).toMatchObject({ error: "already_used", fatal: true });
  });

  it("keeps polling the legacy device flow with poll_secret and consent retry", async () => {
    fetchMock
      .mockResolvedValueOnce(json({ code: "consent_required", consent_version: "4" }, 403))
      .mockResolvedValueOnce(json({ ok: true }))
      .mockResolvedValueOnce(json({ token: "jwt-2" }));
    const r = await freepi.pollToken(freepi.config, "dev-1", null, { _freepiPollSecret: "dps" });
    expect(r).toEqual({ ok: true, data: { access_token: "jwt-2" } });
    expect(JSON.parse(fetchMock.mock.calls[0][1].body)).toMatchObject({ session_id: "dev-1", poll_secret: "dps" });
    expect(JSON.parse(fetchMock.mock.calls[2][1].body)).toMatchObject({ session_id: "dev-1", poll_secret: "dps" });
  });
});
