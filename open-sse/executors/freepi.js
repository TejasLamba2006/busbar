import { randomUUID } from "node:crypto";
import { DefaultExecutor } from "./default.js";
import {
  freepiSessionId, freepiUserAgent, getCachedFreepiCostArm, getCachedFreepiVersion, getFreepiClientVersion,
} from "../services/freepiModels.js";
import { fetchFreepiAd, reportFreepiImpression } from "../services/freepiAds.js";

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
      await getFreepiClientVersion(true, token);
      return maybeImpression(await super.execute(withHeaders(args, completionHeaders(token, turnId))));
    }
    return result;
  }
}
