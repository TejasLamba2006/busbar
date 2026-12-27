import { PROVIDER_OAUTH } from "open-sse/providers/index.js";
import { freepiUserAgent, getCachedFreepiVersion } from "open-sse/services/freepiModels.js";

const CONFIG = { ...PROVIDER_OAUTH["freepi"] };
const JSON_HEADERS = { "Content-Type": "application/json", Accept: "application/json" };
const REQUEST_TIMEOUT_MS = 10_000;
const POLL_TIMEOUT_MS = 30_000;
const post = (url, body, extra = {}) =>
  fetch(url, {
    method: "POST",
    headers: { ...JSON_HEADERS, "User-Agent": freepiUserAgent(), ...extra },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    redirect: "error",
  });

// free-pi-cli sends the IANA timezone and locale with every token poll; the server treats
// a bad/missing value as absent, so this never fails the sign-in.
function deviceReport() {
  try {
    const { timeZone, locale } = Intl.DateTimeFormat().resolvedOptions();
    return { ...(timeZone ? { timezone: timeZone } : {}), ...(locale ? { locale } : {}) };
  } catch {
    return {};
  }
}

function safeUrl(url) {
  return typeof url === "string" && /^https:\/\/\S+$/.test(url) ? url : undefined;
}

// Legacy GitHub device-code flow, kept as the automatic fallback when the server cannot
// start a browser sign-in (older server, 404, or a start failure) — as free-pi-cli does.
async function requestDeviceFlow(config) {
  const res = await post(config.deviceCodeUrl, { poll_secret: true });
  if (!res.ok) throw new Error(`FreePi device flow failed: HTTP ${res.status}`);
  const d = await res.json();
  // Consent must be recorded before /auth/token will issue a JWT.
  const consent = await post(config.consentUrl, {
    session_id: d.session_id,
    consent_version: config.consentVersion,
  });
  if (!consent.ok) throw new Error(`FreePi consent failed: HTTP ${consent.status}`);
  return {
    device_code: d.session_id,
    user_code: d.user_code,
    verification_uri: d.verification_uri,
    verification_uri_complete: d.verification_uri_complete,
    interval: d.interval || 5,
    expires_in: d.expires_in,
    ...(d.poll_secret ? { poll_secret: d.poll_secret } : {}),
  };
}

// New browser OAuth2 "Connect this terminal" sign-in (free-pi-cli runConnectLogin):
// POST /auth/connect/start records consent and returns a one-time https link plus a
// confirmation code; the user approves on freepi.ai and the token is polled below.
async function requestConnectFlow(config) {
  const res = await post(
    config.connectStartUrl,
    {
      consent_version: config.consentVersion,
      client: { os: process.platform, cli_version: getCachedFreepiVersion() },
    },
    { "x-freepi-signin-exp": "1" },
  );
  if (!res.ok) throw new Error(`FreePi browser sign-in failed: HTTP ${res.status}`);
  const d = await res.json().catch(() => null);
  const connectUrl = safeUrl(d?.connect_url);
  if (!d?.session_id || !d?.poll_secret || !connectUrl) {
    throw new Error("FreePi browser sign-in returned an unexpected reply");
  }
  return {
    device_code: d.session_id,
    user_code: d.confirm_code,
    verification_uri: connectUrl,
    verification_uri_complete: connectUrl,
    interval: d.interval || 5,
    expires_in: d.expires_in,
    poll_secret: d.poll_secret,
    connect: true,
  };
}

function fatal(data) {
  return { ok: true, data: { ...data, fatal: true } };
}

// FreePi: GitHub sign-in brokered by api.freepi.ai. Browser OAuth2 first, device flow fallback.
const freepi = {
  config: CONFIG,
  flowType: "device_code",
  requestDeviceCode: async (config) => {
    try {
      return await requestConnectFlow(config);
    } catch {
      // The CLI falls back to the GitHub device code when the browser sign-in cannot start.
      return requestDeviceFlow(config);
    }
  },
  pollToken: async (config, deviceCode, codeVerifier, extraData) => {
    const pollSecret = extraData?._freepiPollSecret;
    if (extraData?._freepiConnect) {
      let res;
      try {
        res = await post(
          config.connectPollUrl,
          { session_id: deviceCode, ...(pollSecret ? { poll_secret: pollSecret } : {}), ...deviceReport() },
        );
      } catch {
        // Transient network failure: keep polling, as free-pi-cli does.
        return { ok: true, data: { error: "authorization_pending" } };
      }
      const data = await res.json().catch(() => ({}));
      if (res.ok && data?.token) return { ok: true, data: { access_token: data.token } };
      if (res.ok) {
        if (data?.code === "consent_required") {
          return { ok: true, data: { error: "consent_required", error_description: data?.message } };
        }
        if (typeof data?.retry_after === "number" && data.retry_after > 0) {
          return { ok: true, data: { error: "slow_down", error_description: data?.message } };
        }
        return { ok: true, data: { error: "authorization_pending", error_description: data?.message } };
      }
      if (res.status === 403 && data?.code === "denied") {
        return fatal({ error: "access_denied", error_description: data?.message || "Sign-in was cancelled in the browser." });
      }
      if (res.status === 410 || data?.code === "expired" || data?.message === "expired_token") {
        return fatal({ error: "expired_token", error_description: data?.message || "The sign-in link expired." });
      }
      if (data?.code === "access_denied") {
        return fatal({ error: "access_denied", error_description: data?.message });
      }
      if (res.status === 409 && data?.code === "already_used") {
        return fatal({
          error: "already_used",
          error_description: data?.message || "The browser sign-in completed, but the reply was lost. Try again.",
        });
      }
      if (res.status === 403 && data?.code === "consent_required") {
        return { ok: true, data: { error: "consent_required", error_description: data?.message } };
      }
      if (res.status === 426 || data?.code === "upgrade_required") {
        return fatal({ error: "upgrade_required", error_description: data?.message || "Upgrade required." });
      }
      // 5xx / 429 / unknown 4xx: treat like a dropped connection so the poll keeps trying
      // (a busy deploy proxy answers 502/503/504); the server's own text shows if it persists.
      if (res.status >= 500 || res.status === 429) {
        return { ok: true, data: { error: "authorization_pending" } };
      }
      return fatal({ error: data?.code || `http_${res.status}`, error_description: data?.message });
    }

    // Legacy GitHub device flow: POST /auth/token (consent is retried on 403 consent_required).
    let res = await post(config.tokenUrl, {
      session_id: deviceCode,
      ...(pollSecret ? { poll_secret: pollSecret } : {}),
      ...deviceReport(),
    });
    let data = await res.json().catch(() => ({}));
    if (res.status === 403 && data?.code === "consent_required") {
      await post(config.consentUrl, {
        session_id: deviceCode,
        consent_version: data.consent_version || config.consentVersion,
      });
      res = await post(config.tokenUrl, {
        session_id: deviceCode,
        ...(pollSecret ? { poll_secret: pollSecret } : {}),
        ...deviceReport(),
      });
      data = await res.json().catch(() => ({}));
    }
    if (res.ok && data?.token) return { ok: true, data: { access_token: data.token } };
    // Anything without a token is "still waiting" unless the server says otherwise.
    const fatalStatus = res.status >= 400 && res.status !== 403 && res.status !== 429 && res.status < 500;
    return {
      ok: true,
      data: {
        error: fatalStatus ? data?.code || `http_${res.status}` : "authorization_pending",
        error_description: data?.message,
        ...(data?.retry_after ? { error: "slow_down" } : {}),
      },
    };
  },
  postExchange: async (tokens) => {
    const headers = { Authorization: `Bearer ${tokens.access_token}`, Accept: "application/json", "User-Agent": freepiUserAgent() };
    const res = await fetch(CONFIG.meUrl, { headers });
    const me = res.ok ? await res.json().catch(() => ({})) : {};
    if (me?.consent_version == null && res.ok) {
      await post(`${CONFIG.meUrl}/consent`, { consent_version: CONFIG.consentVersion }, headers);
    }
    return { me };
  },
  mapTokens: (tokens, extra) => ({
    accessToken: tokens.access_token,
    apiKey: tokens.access_token,
    expiresIn: 90 * 86400,
    email: extra?.me?.email || extra?.me?.github_login || extra?.me?.login || undefined,
    displayName: extra?.me?.github_login || extra?.me?.login || undefined,
    providerSpecificData: { tier: extra?.me?.tier, lane: extra?.me?.lane },
  }),
};

export default freepi;
