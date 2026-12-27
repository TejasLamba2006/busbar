/**
 * FreePi banner ads for the dashboard: GET /ads/next when a person opens the provider page,
 * POST /ads/impression only once the page says that person saw the card.
 */
import { createHash, randomUUID } from "node:crypto";
import { arch } from "node:os";
import { freepiSessionId, freepiUserAgent, getCachedFreepiVersion, getFreepiClientVersion } from "./freepiModels.js";

const ADS_URL = "https://api.freepi.ai/ads";
// Above the server's 4 s Gravity wait (free-pi-cli api.ts REQUEST_TIMEOUT_MS).
const AD_REQUEST_TIMEOUT_MS = 6_500;
const IMP_TIMEOUT_MS = 3_000;
const MAX_SERVED = 200;

// `${connectionId}\n${adId}` -> what reporting needs.
// On globalThis: Next loads this module separately per route, and GET and POST must share it.
const served = (globalThis.__busbarFreepiAds ??= new Map());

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

function identityHeaders(token, sessionId) {
  return {
    Authorization: `Bearer ${token}`,
    "Content-Type": "application/json",
    "User-Agent": freepiUserAgent(),
    "x-client-version": getCachedFreepiVersion(),
    "x-session-id": sessionId,
  };
}

function isGravityImpUrl(raw) {
  try {
    const u = new URL(raw);
    return u.protocol === "https:" && /(^|\.)trygravity\.(ai|com)$/.test(u.hostname);
  } catch {
    return false;
  }
}

const httpsUrl = (raw) => (typeof raw === "string" && raw.startsWith("https://") ? raw : undefined);

/** The ad to show for this connection (browser-safe fields only), or null. */
export async function fetchFreepiAd(connectionId, token) {
  await getFreepiClientVersion(false, token);
  const sessionId = freepiSessionId({ connectionId });
  const res = await fetch(`${ADS_URL}/next?slot=banner`, {
    headers: {
      ...identityHeaders(token, sessionId),
      "x-client-os": process.platform,
      "x-client-arch": arch(),
      "x-ad-layout": "2",
      "x-ad-trigger": "launch",
      "x-turn-id": randomUUID(),
      "x-ad-context": "none",
      ...localeHeaders(),
      "x-gravity-context": gravityContext(token, sessionId),
    },
    signal: AbortSignal.timeout(AD_REQUEST_TIMEOUT_MS),
    redirect: "error",
  });
  if (res.status !== 200) return null;
  const ad = await res.json();
  if (!ad?.ad_id || !ad?.click_token || !ad.creative) return null;

  const key = `${connectionId}\n${ad.ad_id}`;
  const previous = served.get(key);
  served.delete(key);
  served.set(key, {
    clickToken: ad.click_token,
    impUrl: ad.source === "gravity" ? ad.imp_url : undefined,
    reported: previous?.clickToken === ad.click_token && previous.reported,
  });
  if (served.size > MAX_SERVED) served.delete(served.keys().next().value);

  const { headline, body, cta, brand_name: brandName, image_url: imageUrl, icon_url: iconUrl } = ad.creative;
  return {
    adId: ad.ad_id,
    headline,
    body,
    cta,
    brandName,
    imageUrl: httpsUrl(imageUrl) || httpsUrl(iconUrl),
    // FreePi's own ads carry the token inside this redirect link, so it must reach the browser whole.
    clickUrl: httpsUrl(ad.click_url),
  };
}

/** Returns null when there is no unreported ad to report, else whether FreePi accepted it. */
export async function reportFreepiImpression(connectionId, token, adId) {
  const ad = served.get(`${connectionId}\n${adId}`);
  if (!ad || ad.reported) return null;
  // Claimed before any await: two tabs must not report twice, and a failure is not retried.
  ad.reported = true;

  let impFired = false;
  if (isGravityImpUrl(ad.impUrl)) {
    try {
      // Manual redirects: nothing outside the pixel hosts is ever fetched.
      const pixel = await fetch(ad.impUrl, { redirect: "manual", signal: AbortSignal.timeout(IMP_TIMEOUT_MS) });
      impFired = pixel.status < 400;
    } catch {
      // still record the view with FreePi
    }
  }
  const res = await fetch(`${ADS_URL}/impression`, {
    method: "POST",
    headers: identityHeaders(token, freepiSessionId({ connectionId })),
    body: JSON.stringify({ ad_id: adId, click_token: ad.clickToken, ...(impFired ? { imp_fired: true } : {}) }),
    signal: AbortSignal.timeout(AD_REQUEST_TIMEOUT_MS),
    redirect: "error",
  });
  return res.ok;
}

export function resetFreepiAdsForTests() {
  served.clear();
}
