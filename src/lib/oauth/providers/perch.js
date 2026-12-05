import { PROVIDER_OAUTH } from "open-sse/providers/index.js";

const CONFIG = { ...PROVIDER_OAUTH["perch"] };

// Perch CLI login = Supabase PKCE (GoTrue). The app publishes the Supabase project URL +
// anon key at /api/perch-terminal/cli-auth/config; we talk to GoTrue directly
// (/auth/v1/authorize + /auth/v1/token?grant_type=pkce) instead of pulling in supabase-js.
export async function loadPerchAuthConfig(configUrl = CONFIG.configUrl) {
  const res = await fetch(configUrl, { headers: { Accept: "application/json" }, signal: AbortSignal.timeout(10000) });
  const c = res.ok ? await res.json().catch(() => null) : null;
  const supabaseUrl = c?.supabaseUrl?.trim().replace(/\/+$/, "");
  const anonKey = c?.supabaseAnonKey?.trim();
  if (!supabaseUrl || !anonKey) throw new Error(`Perch auth config unavailable (HTTP ${res.status})`);
  const providers = new Set(c.providers || []);
  const appUrl = (c.appUrl || CONFIG.appUrl || "https://app.perchai.app").trim().replace(/\/+$/, "");
  return {
    // Token/refresh calls go through Perch's own GoTrue proxy (`/data-edge`, the CLI's "edge" mode).
    // Calling the Supabase project directly with this publishable key answers 401 "Unregistered API key".
    supabaseUrl: `${appUrl}/data-edge`,
    anonKey,
    authUrl: c.authUrl?.trim().replace(/\/+$/, "") || supabaseUrl,
    provider: providers.has("google") ? "google" : providers.has("github") ? "github" : "google",
  };
}

// A pasted value may be the raw code or the full callback URL.
function extractCode(input) {
  const s = String(input || "").trim();
  if (/^[A-Za-z0-9-]{20,}$/.test(s)) return s;
  try {
    const u = new URL(s.includes("://") ? s : `http://${s}`);
    const err = u.searchParams.get("error_description") || u.searchParams.get("error");
    if (err) throw new Error(`Perch sign-in failed: ${err}`);
    return u.searchParams.get("code") || s;
  } catch (e) {
    if (e.message?.startsWith("Perch")) throw e;
    return s;
  }
}

const perch = {
  config: CONFIG,
  flowType: "authorization_code_pkce",
  prepareConfig: async (config) => ({ ...config, ...(await loadPerchAuthConfig(config.configUrl)) }),
  buildAuthUrl: (config, redirectUri, _state, codeChallenge) => {
    const params = new URLSearchParams({
      provider: config.provider,
      redirect_to: redirectUri,
      code_challenge: codeChallenge,
      code_challenge_method: "s256",
      ...(config.provider === "google" ? { prompt: "select_account" } : {}),
    });
    return `${config.authUrl}/auth/v1/authorize?${params}`;
  },
  exchangeToken: async (config, code, _redirectUri, codeVerifier) => {
    const res = await fetch(`${config.supabaseUrl}/auth/v1/token?grant_type=pkce`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Accept: "application/json", apikey: config.anonKey },
      body: JSON.stringify({ auth_code: extractCode(code), code_verifier: codeVerifier }),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok || !data.access_token) {
      throw new Error(`Perch token exchange failed: ${data.error_description || data.msg || data.error || `HTTP ${res.status}`}`);
    }
    // Perch's server checks signup_source === "cli" in the user metadata to allow
    // hosted-model access. Without this the account gets "Direct API access is not
    // included" (perch_surface_required). The real CLI does the same call right after
    // exchangeCodeForSession. Best-effort: a failure here doesn't block login.
    const src = data.user?.user_metadata?.signup_source;
    if (!src || src === "unknown") {
      await fetch(`${config.supabaseUrl}/auth/v1/user`, {
        method: "PUT",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${data.access_token}`, apikey: config.anonKey },
        body: JSON.stringify({ data: { signup_source: "cli" } }),
      }).catch(() => {});
    }
    return { ...data, supabase_url: config.supabaseUrl, anon_key: config.anonKey };
  },
  mapTokens: (tokens) => ({
    accessToken: tokens.access_token,
    refreshToken: tokens.refresh_token,
    expiresIn: tokens.expires_in,
    email: tokens.user?.email,
    displayName: tokens.user?.user_metadata?.full_name || tokens.user?.email,
    providerSpecificData: {
      userId: tokens.user?.id,
      supabaseUrl: tokens.supabase_url,
      anonKey: tokens.anon_key,
    },
  }),
};

export default perch;
