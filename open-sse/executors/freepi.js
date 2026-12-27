import { createHash, randomUUID } from "node:crypto";
import { arch, release } from "node:os";
import { DefaultExecutor } from "./default.js";
import { getCachedFreepiVersion, getCachedFreepiCostArm, getFreepiClientVersion } from "../services/freepiModels.js";

const ADS_URL = "https://api.freepi.ai/ads";
// Above the server's 4 s Gravity wait (free-pi-cli api.ts REQUEST_TIMEOUT_MS).
const AD_REQUEST_TIMEOUT_MS = 6_500;
const IMP_TIMEOUT_MS = 3_000;
const AD_INLINE_TURN_FREQUENCY = 5;
const AD_CONTEXT_OPT_OUT = "none";
const AD_LAYOUT = "2";
const TURN_HEADER = "x-turn-id";
const AD_TOKEN_HEADER = "x-freepi-ad-token";
const AD_CONTEXT_HEADER = "x-ad-context";
// pi's openai-completions provider identifies itself with this exact
// User-Agent (pi-ai utils/pi-user-agent.ts). FreePi's server uses the
// completion User-Agent to recognise its own CLI; without it a plain
// undici/Node request looks like a separate third-party app.
const PI_USER_AGENT = `pi (${process.platform} ${release()}; ${arch()})`;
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

// base64url(JSON({ sessionId, userId? })), userId = sha256(JWT sub), as free-pi-cli sends it.
function gravityContext(token, sessionId) {
  let userId;
  try {
    const sub = JSON.parse(Buffer.from(String(token).split(".")[1], "base64url").toString()).sub;
    if (sub) userId = createHash("sha256").update(String(sub)).digest("hex");
  } catch {
    // opaque token: no userId
  }
  return Buffer.from(JSON.stringify({ sessionId, ...(userId ? { userId } : {}) })).toString("base64url");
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
    [AD_CONTEXT_HEADER]: AD_CONTEXT_OPT_OUT,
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
    [AD_CONTEXT_HEADER]: AD_CONTEXT_OPT_OUT,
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

  buildHeaders(credentials, stream = true, url, model, body = null) {
    const headers = super.buildHeaders(credentials, stream, url, model, body);
    headers.Authorization = `Bearer ${credentials?.accessToken || credentials?.apiKey}`;
    headers["x-client-version"] = getCachedFreepiVersion();
    headers["x-session-id"] = stableSessionId(credentials);
    // pi-ai also sends the session as session_id + x-client-request-id on
    // every completion (createClient in openai-completions.ts).
    headers["session_id"] = stableSessionId(credentials);
    headers["x-client-request-id"] = stableSessionId(credentials);
    headers["User-Agent"] = PI_USER_AGENT;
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
