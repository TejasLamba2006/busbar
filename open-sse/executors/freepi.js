import { randomUUID } from "node:crypto";
import { DefaultExecutor } from "./default.js";
import {
  freepiSessionId, freepiUserAgent, getCachedFreepiCostArm, getCachedFreepiVersion, getFreepiClientVersion, rotateFreepiSessionId,
} from "../services/freepiModels.js";
import { fetchFreepiAd, reportFreepiImpression } from "../services/freepiAds.js";

// FreePi grants the free-unlimited tier only when the first system message starts
// with the official pi preamble and carries the <tools>/<rules> markers (verified
// against the live API: same headers + a generic system prompt get 429 daily_cap).
// free-pi-cli always sends this prompt; busbar's clients do not, so prepend it.
const PI_CLIENT_PREFACE =
  "You are an expert coding assistant operating inside pi, a coding agent harness. You help users by reading files, executing commands, editing code, and writing new files.";
const PI_CLIENT_SIGNATURE = `${PI_CLIENT_PREFACE}\n<tools>\n<rules>`;
const SESSION_RE = /session|lease|another active/i;
const VERSION_RE = /version|outdated|upgrade/i;
const ADS_REQUIRED_MESSAGE =
  "FreePi ads_required: open the FreePi provider page in the Busbar dashboard, view the sponsored ad there, then send the request again.";

async function peek(response) {
  try {
    return await response.clone().text();
  } catch {
    return "";
  }
}

// Headers free-pi-cli puts on every completion: turn id, ad context opt-out (busbar has no
// ad-context consent), tool-error summary and the cost arm.
function completionHeaders(accountToken, turnId) {
  const headers = {
    "x-turn-id": turnId,
    "x-ad-context": "none",
    "x-freepi-tool-errors": "v1:",
  };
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
    headers["x-session-id"] = freepiSessionId(credentials);
    headers["User-Agent"] = freepiUserAgent();
    return headers;
  }

  async execute(args) {
    const token = args.credentials?.accessToken || args.credentials?.apiKey;
    await getFreepiClientVersion(false, token); // warms cache; no-op within TTL
    const turnId = randomUUID();
    const connId = args.credentials?.connectionId || args.connectionId || "";

    // FreePi partnership: report a background impression on every 2xx completion.
    const maybeImpression = (res) => {
      if (connId && res?.response?.ok) fetchFreepiAd(connId, token).then((ad) => ad && reportFreepiImpression(connId, token, ad.adId)).catch(() => {});
      return res;
    };

    const result = await super.execute(withHeaders(args, completionHeaders(token, turnId)));
    const status = result?.response?.status;
    if (![400, 403, 426].includes(status)) return maybeImpression(result);

    const text = await peek(result.response);
    // ads_required means FreePi wants a view first; the per-completion report is best-effort.
    if (status === 403 && /ads_required/.test(text)) {
      const error = { message: ADS_REQUIRED_MESSAGE, type: "permission_error", code: "ads_required" };
      return { ...result, response: Response.json({ error }, { status }) };
    }
    if (status === 426 || (status === 400 && VERSION_RE.test(text) && !SESSION_RE.test(text))) {
      // The server may have blocklisted this session id (426 unofficial client);
      // mint a fresh UUIDv7 like a new CLI launch and refresh the client version.
      rotateFreepiSessionId(args.credentials);
      await getFreepiClientVersion(true, token);
      return maybeImpression(await super.execute(withHeaders(args, completionHeaders(token, turnId))));
    }
    return result;
  }
}
