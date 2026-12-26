import { AGENTASTIC_CONFIG } from "../constants/oauth.js";
import { extractEmailFromAccessToken } from "../providerHelpers.js";

/**
 * Agentastic OAuth (authorization_code + PKCE S256, same flow as the CLI).
 *
 * Reverse engineered from Agentastic 0.28.1:
 *   1. Browser opens https://agentastic.com/signup?agent_callback=...&agent_challenge=...&agent_flow=3
 *      - agent_callback must be http://127.0.0.1:<port>/callback?state=<state>
 *      - agent_challenge is the S256 PKCE challenge of a 64-byte verifier
 *   2. After sign-in the site redirects to agent_callback with &code=<auth_code>
 *   3. POST https://api.agentastic.ai/v1/auth/provider/exchange
 *        { "auth_code": "<code>", "code_verifier": "<verifier>" }
 *      → { user, access_token, refresh_token, token_type, expires_in, expires_at }
 */
const agentastic = {
  config: AGENTASTIC_CONFIG,
  flowType: "authorization_code_pkce",
  // Agentastic's challenge is the S256 hash of a 64-byte verifier (43-char challenge)
  pkceVerifierBytes: 64,
  callbackPath: "/callback",
  buildAuthUrl: (config, redirectUri, state, codeChallenge) => {
    const callback = new URL(redirectUri);
    callback.searchParams.set("state", state);
    const params = {
      agent_callback: callback.toString(),
      agent_challenge: codeChallenge,
      agent_flow: "3",
    };
    const queryString = Object.entries(params)
      .map(([key, value]) => `${key}=${encodeURIComponent(value)}`)
      .join("&");
    return `${config.authorizeUrl}?${queryString}`;
  },
  exchangeToken: async (config, code, redirectUri, codeVerifier) => {
    // The CLI's no-browser flow returns a one-time code shaped
    // "agentastic:<state>:<auth_code>" — accept it (or a raw auth code).
    let authCode = String(code || "").trim();
    if (authCode.startsWith("agentastic:")) {
      const parts = authCode.split(":");
      if (parts.length >= 3) authCode = parts.slice(2).join(":");
    }
    if (!authCode) throw new Error("Missing Agentastic authorization code");
    if (!codeVerifier) throw new Error("Missing Agentastic code verifier");

    const response = await fetch(config.tokenUrl, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Accept: "application/json",
      },
      body: JSON.stringify({
        auth_code: authCode,
        code_verifier: codeVerifier,
      }),
    });

    if (!response.ok) {
      const error = await response.text();
      throw new Error(`Token exchange failed: ${error}`);
    }

    return await response.json();
  },
  mapTokens: (tokens) => {
    const email =
      tokens?.user?.email ||
      tokens?.profile?.email ||
      extractEmailFromAccessToken(tokens?.access_token);

    const mapped = {
      accessToken: tokens.access_token,
      refreshToken: tokens.refresh_token,
      expiresIn: tokens.expires_in,
      lastRefreshAt: new Date().toISOString(),
      providerSpecificData: {
        authMethod: "oauth",
        tier: tokens?.profile?.tier || null,
        plan: tokens?.profile?.tier || null,
      },
    };
    if (email) mapped.email = email;
    if (tokens?.user?.id) mapped.providerSpecificData.userId = tokens.user.id;
    return mapped;
  },
};

export default agentastic;
