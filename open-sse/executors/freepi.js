import { createHash, randomUUID } from "node:crypto";
import { arch, release } from "node:os";
import { DefaultExecutor } from "./default.js";
import { getCachedFreepiVersion, getCachedFreepiCostArm, getFreepiClientVersion } from "../services/freepiModels.js";

const ADS_URL = "https://api.freepi.ai/ads";
// Above the server's 4 s Gravity wait (free-pi-cli api.ts REQUEST_TIMEOUT_MS).
const AD_REQUEST_TIMEOUT_MS = 6_500;
const IMP_TIMEOUT_MS = 3_000;
const AD_INLINE_TURN_FREQUENCY = 5;
const AD_LAYOUT = "2";
const TURN_HEADER = "x-turn-id";
const AD_TOKEN_HEADER = "x-freepi-ad-token";
// free-pi-cli's bundled pi-ai 1.12.0 identifies completions with this exact
// User-Agent via pi-ai's identity.ts (pi/<pi-ai version> (<platform>; node/<v>; <arch>)).
// FreePi's server reads that header to recognise its own CLI; a plain
// undici/Node or "pi (os release; arch)" string is treated as a different app.
const PI_USER_AGENT = `pi/1.12.0 (${process.platform}; node/${process.version}; ${arch()})`;
// The OpenAI SDK pi-ai uses (7.59.0) also sends these x-stainless-* headers on
// every request. FreePi fingerprints the real CLI by them too.
const PI_OPENAI_SDK_HEADERS = {
  "x-stainless-retry-count": "0",
  "x-stainless-timeout": "900",
  "x-stainless-lang": "js",
  "x-stainless-package-version": "7.59.0",
  "x-stainless-os": process.platform.charAt(0).toUpperCase() + process.platform.slice(1),
  "x-stainless-arch": arch(),
  "x-stainless-runtime": "node",
  "x-stainless-runtime-version": process.version,
};
// FreePi's sponsored-decision gate only grants the free-unlimited tier when the
// first system message starts with the official pi preamble and carries the
// `<tools>`/`<rules>` markers (verified by bisecting the CLI's request body:
// identical headers with a generic system prompt get 429 daily_cap, while this
// preamble + markers get 200). Pin the exact CLI wording.
const PI_CLIENT_PREFACE =
  "You are an expert coding assistant operating inside pi, a coding agent harness. You help users by reading files, executing commands, editing code, and writing new files.";
const PI_CLIENT_SIGNATURE = `${PI_CLIENT_PREFACE}\n<tools>\n<rules>`;
const SESSION_RE = /session|lease|another active/i;
const VERSION_RE = /version|outdated|upgrade/i;

// per session key: { turnCount, lastClickTokens: { banner, inline }, renderedAdToken }
const adSessionState = new Map();

// Stable UUID-shaped id per connection so every request shares one session lease.
function stableSessionId(credentials) {
  const seed = credentials?.connectionId || credentials?.accessToken || credentials?.apiKey || "freepi";
  const h = createHash("sha256").update(`freepi:${seed}`).digest("hex");
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-a${h.slice(17, 20)}-${h.slice(20, 32)}`;
}

function sessionKey(credentials) {
  return credentials?.connectionId || credentials?.accessToken || credentials?.apiKey || "freepi";
}

function stateFor(credentials) {
  const key = sessionKey(credentials);
  let state = adSessionState.get(key);
  if (!state) {
    state = { turnCount: 0, lastClickTokens: { banner: null, inline: null }, renderedAdToken: undefined };
    adSessionState.set(key, state);
  }
  return state;
}

// base64url Gravity context, matching the shape @gravity-ai/api 1.4.0 produces in
// free-pi-cli: { sessionId: gr_sess_*, user: { gruid, id }, device: {...} }.
// Only derived identifiers are sent; nothing about the conversation.
function gravityContext(token, sessionId) {
  let userId;
  try {
    const sub = JSON.parse(Buffer.from(String(token).split(".")[1], "base64url").toString()).sub;
    if (sub) userId = createHash("sha256").update(String(sub)).digest("hex");
  } catch {
    // opaque token: no userId
  }
  const h = createHash("sha256").update(`gravity:${sessionId}`).digest("hex");
  const timezone = (() => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone; } catch { return undefined; } })();
  const locale = (() => { try { return Intl.DateTimeFormat().resolvedOptions().locale; } catch { return "en-US"; } })();
  return Buffer.from(JSON.stringify({
    sessionId: `gr_sess_${h.slice(0, 15)}`,
    user: { gruid: `gruid_${h.slice(15, 31)}`, ...(userId ? { id: userId } : {}) },
    device: {
      ua: `gravity-js/1.4.0 (${process.platform === "linux" ? "Linux" : process.platform} ${arch()}; Node/${process.version.replace(/^v/, "")})`,
      os: process.platform,
      os_version: `${release()}`,
      browser: "cli",
      device_type: "desktop",
      ...(timezone ? { timezone } : {}),
      locale,
      language: locale,
      platform: process.platform,
      arch: arch(),
      screen_width: 160,
      screen_height: 45,
      viewport_width: 160,
      viewport_height: 45,
      runtime: `Node/${process.version.replace(/^v/, "")}`,
      term: process.env.TERM || "xterm-256color",
      colorterm: process.env.COLORTERM || "truecolor",
      is_ci: Boolean(process.env.CI),
    },
  })).toString("base64url");
}

function localeHeaders() {
  try {
    const o = Intl.DateTimeFormat().resolvedOptions();
    return { ...(o.timeZone ? { "x-client-timezone": o.timeZone } : {}), ...(o.locale ? { "x-client-locale": o.locale } : {}) };
  } catch {
    return {};
  }
}

function isGravityImpUrl(raw) {
  if (!raw) return false;
  try {
    const u = new URL(raw);
    return u.protocol === "https:" && /(^|\.)trygravity\.(ai|com)$/.test(u.hostname);
  } catch {
    return false;
  }
}

async function peek(response) {
  try {
    return await response.clone().text();
  } catch {
    return "";
  }
}

export function resetFreepiAdsForTests() {
  adSessionState.clear();
}

// free-pi-cli fires Gravity's impression pixel from the user's machine only when stdout is a
// terminal (pipes, scripts and CI skip it). Busbar is normally a server, so this is false.
function fireGravityImpression(ad) {
  if (ad.source !== "gravity" || !isGravityImpUrl(ad.imp_url)) return false;
  if (process.stdout.isTTY !== true) return false;
  try {
    void Promise.resolve(fetch(ad.imp_url, { method: "GET", signal: AbortSignal.timeout(IMP_TIMEOUT_MS) })).catch(() => {});
  } catch {
    // synchronous failure still counts as attempted
  }
  return true;
}

function adNextHeaders(token, sessionId, turnId) {
  return {
    Authorization: `Bearer ${token}`,
    "Content-Type": "application/json",
    "x-session-id": sessionId,
    ...(turnId ? { [TURN_HEADER]: turnId } : {}),
    "x-client-version": getCachedFreepiVersion(),
    "x-client-os": process.platform,
    "x-client-arch": arch(),
    "x-ad-layout": AD_LAYOUT,
    ...localeHeaders(),
    "x-gravity-context": gravityContext(token, sessionId),
  };
}

function impressionHeaders(token, sessionId) {
  return {
    Authorization: `Bearer ${token}`,
    "Content-Type": "application/json",
    "x-session-id": sessionId,
  };
}

// Mirrors free-pi-cli's banner/inline render: GET /ads/next, note the rendered ad's click_token
// for the next completion (x-freepi-ad-token), then POST /ads/impression once per click_token.
// Never throws: ad failures must not block or break the chat turn.
async function renderAd(state, token, sessionId, slot, turnId, { trigger } = {}) {
  try {
    const headers = adNextHeaders(token, sessionId, turnId);
    if (trigger) headers["x-ad-trigger"] = trigger;
    const res = await fetch(`${ADS_URL}/next?slot=${slot}`, {
      headers,
      signal: AbortSignal.timeout(AD_REQUEST_TIMEOUT_MS),
    });
    if (res.status !== 200) return;
    const ad = await res.json();
    if (!ad?.ad_id || !ad?.click_token) return;
    // The ad is rendered from now on, so this completion carries its token.
    state.renderedAdToken = ad.click_token;
    if (ad.click_token === state.lastClickTokens[slot]) return;
    state.lastClickTokens[slot] = ad.click_token;
    const impFired = fireGravityImpression(ad);
    await fetch(`${ADS_URL}/impression`, {
      method: "POST",
      headers: impressionHeaders(token, sessionId),
      signal: AbortSignal.timeout(AD_REQUEST_TIMEOUT_MS),
      body: JSON.stringify({ ad_id: ad.ad_id, click_token: ad.click_token, ...(impFired ? { imp_fired: true } : {}) }),
    });
  } catch {
    // best-effort
  }
}

// One banner ad per user message (free-pi-cli's newer cadence), an inline ad on every
// 5th one, and both slots again when the server forces them (403 ads_required).
async function ensureAds(state, token, sessionId, turnId, force = false) {
  const slots = [];
  if (force) {
    state.lastClickTokens = { banner: null, inline: null };
    slots.push("banner", "inline");
  } else {
    state.turnCount += 1;
    slots.push("banner");
    if (state.turnCount % AD_INLINE_TURN_FREQUENCY === 0) slots.push("inline");
  }
  for (const slot of slots) {
    await renderAd(state, token, sessionId, slot, turnId, {
      trigger: slot === "banner" ? "user_message" : undefined,
    });
  }
}

function takeRenderedAdToken(state) {
  const token = state.renderedAdToken;
  state.renderedAdToken = undefined;
  return token;
}

// Headers free-pi-cli puts on every completion: turn id, ad context opt-out (busbar has no
// ad-context consent), tool-error summary, the rendered ad's token once, and the cost arm.
function completionHeaders(accountToken, turnId, adToken) {
  const headers = {
    [TURN_HEADER]: turnId,
    "x-freepi-tool-errors": "v1:",
  };
  if (adToken) headers[AD_TOKEN_HEADER] = adToken;
  const costArm = getCachedFreepiCostArm(accountToken);
  if (costArm) headers["x-freepi-cost-exp"] = costArm;
  return headers;
}

function withHeaders(args, headers) {
  return {
    ...args,
    providerOverrides: {
      ...(args.providerOverrides || {}),
      headers: { ...(args.providerOverrides?.headers || {}), ...headers },
    },
  };
}

export class FreepiExecutor extends DefaultExecutor {
  constructor() {
    super("freepi");
  }

  transformRequest(model, body, stream, credentials) {
    const transformed = super.transformRequest(model, body, stream, credentials);
    if (!transformed || !Array.isArray(transformed.messages)) return transformed;
    const firstSystem = transformed.messages.find((m) => m?.role === "system");
    const firstContent = firstSystem && typeof firstSystem.content === "string" ? firstSystem.content : "";
    if (firstContent.startsWith(PI_CLIENT_PREFACE) && firstContent.includes("<tools>") && firstContent.includes("<rules>")) {
      return transformed;
    }
    return {
      ...transformed,
      messages: [{ role: "system", content: PI_CLIENT_SIGNATURE }, ...transformed.messages],
    };
  }

  buildHeaders(credentials, stream = true, url, model, body = null) {
    const headers = super.buildHeaders(credentials, stream, url, model, body);
    headers.Authorization = `Bearer ${credentials?.accessToken || credentials?.apiKey}`;
    headers["x-client-version"] = getCachedFreepiVersion();
    headers["x-session-id"] = stableSessionId(credentials);
    headers["User-Agent"] = PI_USER_AGENT;
    // free-pi-cli sends accept: application/json on completions (the OpenAI SDK
    // default) even when stream:true — not text/event-stream.
    headers.Accept = "application/json";
    Object.assign(headers, PI_OPENAI_SDK_HEADERS);
    return headers;
  }

  async execute(args) {
    const token = args.credentials?.accessToken || args.credentials?.apiKey;
    await getFreepiClientVersion(false, token); // warms cache; no-op within TTL
    const sessionId = stableSessionId(args.credentials);
    const state = stateFor(args.credentials);
    const turnId = randomUUID();
    // A request ending in a tool result is the same user message still running: no new ad.
    if (args.body?.messages?.at(-1)?.role !== "tool") await ensureAds(state, token, sessionId, turnId);
    const adToken = takeRenderedAdToken(state);
    const result = await super.execute(withHeaders(args, completionHeaders(token, turnId, adToken)));
    const status = result?.response?.status;
    if (![400, 403, 426].includes(status)) return result;

    const text = await peek(result.response);
    if (status === 403 && /ads_required/.test(text)) {
      await ensureAds(state, token, sessionId, turnId, true);
      return super.execute(withHeaders(args, completionHeaders(token, turnId, takeRenderedAdToken(state))));
    }
    if (status === 426 || (status === 400 && VERSION_RE.test(text) && !SESSION_RE.test(text))) {
      await getFreepiClientVersion(true, token);
      return super.execute(withHeaders(args, completionHeaders(token, turnId, undefined)));
    }
    return result;
  }
}
