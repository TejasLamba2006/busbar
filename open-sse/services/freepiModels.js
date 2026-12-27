import { randomBytes } from "node:crypto";

/**
 * FreePi live catalog + client version resolver.
 * Mirrors free-pi-cli's startup check (update-check.ts):
 *   GET https://api.freepi.ai/client-version
 *   -> { min, latest, models: [{ id, name, ... }], notice, default_model, cost_experiment }
 * The request carries the stored JWT and `x-freepi-cost-exp: 1` when a token is known,
 * refuses redirects and times out after 3 s.
 * Cached in memory for 30 minutes.
 */
const CLIENT_VERSION_URL = "https://api.freepi.ai/client-version";
const TTL_MS = 30 * 60 * 1000;
const REQUEST_TIMEOUT_MS = 3_000;
// Version reported when /client-version cannot be read, matching the emulated free-pi-cli release.
export const FREEPI_FALLBACK_VERSION = "0.6.46";

let cache = null; // { at, version, min, latest, models, notice, defaultModel, costArm }
let inflight = null;

async function load(force, token = null) {
  if (!force && cache && Date.now() - cache.at < TTL_MS) return cache;
  if (inflight) return inflight;
  inflight = (async () => {
    try {
      const headers = { "User-Agent": freepiUserAgent() };
      if (token) {
        headers.Authorization = `Bearer ${token}`;
        headers["x-freepi-cost-exp"] = "1";
      }
      const res = await fetch(CLIENT_VERSION_URL, {
        headers,
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
        redirect: "error",
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = await res.json();
      cache = {
        at: Date.now(),
        // free-pi-cli reports its own release; when it is below `min` the CLI updates and retries.
        // Busbar has no self-update, so it adopts the server's latest/min it just reported.
        version: data.latest || data.min || FREEPI_FALLBACK_VERSION,
        min: data.min || null,
        latest: data.latest || null,
        models: Array.isArray(data.models) ? data.models : [],
        notice: typeof data.notice === "string" ? data.notice : undefined,
        defaultModel: typeof data.default_model === "string" ? data.default_model : undefined,
        costArm: typeof data?.cost_experiment?.arm === "string" ? data.cost_experiment.arm : undefined,
        token,
      };
    } catch {
      // keep stale data on failure, but back off for the full TTL window
      cache = {
        at: Date.now(),
        version: cache?.version || FREEPI_FALLBACK_VERSION,
        min: cache?.min || null,
        latest: cache?.latest || null,
        models: cache?.models || [],
        notice: cache?.notice,
        defaultModel: cache?.defaultModel,
        costArm: cache?.costArm,
        token: cache?.token,
      };
    } finally {
      inflight = null;
    }
    return cache;
  })();
  return inflight;
}

export function getCachedFreepiVersion() {
  return cache?.version || FREEPI_FALLBACK_VERSION;
}

// Every call to api.freepi.ai identifies as free-pi-cli.
export function freepiUserAgent() {
  return `free-pi-cli/${getCachedFreepiVersion()}`;
}

// free-pi-cli's pi runtime mints a fresh UUIDv7 per launch (createSessionId()) and
// keeps it for that run only. A permanent, hash-derived session id becomes a
// fingerprint FreePi can blocklist ("426 unofficial client"), so mirror the CLI:
// one random UUIDv7 per connection per process, rotated on a 426.
const sessionIds = new Map();

function newSessionId() {
  const b = randomBytes(16);
  const ms = BigInt(Date.now());
  b.writeUIntBE(Number(ms >> 16n), 0, 4);
  b.writeUInt16BE(Number(ms & 0xffffn), 4);
  b[6] = (b[6] & 0x0f) | 0x70;
  b[8] = (b[8] & 0x3f) | 0x80;
  const h = b.toString("hex");
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20, 32)}`;
}

export function freepiSessionId(credentials) {
  const seed = credentials?.connectionId || credentials?.accessToken || credentials?.apiKey || "freepi";
  if (!sessionIds.has(seed)) sessionIds.set(seed, newSessionId());
  return sessionIds.get(seed);
}

export function rotateFreepiSessionId(credentials) {
  const seed = credentials?.connectionId || credentials?.accessToken || credentials?.apiKey || "freepi";
  sessionIds.set(seed, newSessionId());
  return sessionIds.get(seed);
}

// The arm is assigned per account, so never hand one account's arm to another.
export function getCachedFreepiCostArm(token) {
  return cache?.token === token ? cache?.costArm : undefined;
}

export function getCachedFreepiNotice() {
  return cache?.notice;
}

export async function getFreepiClientVersion(force = false, token = null) {
  return (await load(force, token)).version;
}

export async function resolveFreepiModels(token = null, { force = false } = {}) {
  const { models } = await load(Boolean(force), token);
  if (!models.length) return null;
  return {
    models: models.map((m) => ({ id: m.id, name: (m.name || m.id).split(" · ")[0] })),
  };
}

export function resetFreepiCacheForTests() {
  cache = null;
  inflight = null;
  sessionIds.clear();
}
