import { NextResponse } from "next/server";

/**
 * Short-lived server-side relay for OAuth callbacks.
 *
 * The popup's /callback page lives on a different origin than the dashboard for
 * some providers (e.g. Agentastic returns to 127.0.0.1 while the dashboard runs
 * on localhost), and a cross-origin hop through the provider can sever
 * window.opener (COOP). When postMessage/BroadcastChannel/localStorage cannot
 * reach the modal, the callback page POSTs the code here and the modal polls
 * for it under its PKCE state.
 *
 * Entries are one-shot, expire after 10 minutes and are capped so a hostile or
 * buggy client cannot grow the map without bound. Only the callback page's own
 * origin can read an entry back, and the code alone is useless without the
 * modal's code_verifier (which never leaves the browser except to the exchange
 * endpoint it already calls).
 */
const TTL_MS = 10 * 60 * 1000;
const MAX_ENTRIES = 200;

// globalThis keeps the map across Next dev HMR module reloads.
const store = () => {
  if (!globalThis.__oauthCallbackRelay) globalThis.__oauthCallbackRelay = new Map();
  return globalThis.__oauthCallbackRelay;
};

function prune(map) {
  const now = Date.now();
  for (const [key, entry] of map) {
    if (now - entry.at > TTL_MS) map.delete(key);
  }
  while (map.size > MAX_ENTRIES) {
    map.delete(map.keys().next().value);
  }
}

function cleanString(v, max = 16_000) {
  if (typeof v !== "string") return undefined;
  const s = v.trim();
  if (!s || s.length > max) return undefined;
  return s;
}

export async function POST(request) {
  let body;
  try {
    body = await request.json();
  } catch {
    return NextResponse.json({ error: "Invalid request body" }, { status: 400 });
  }
  const state = cleanString(body?.state, 512);
  const code = cleanString(body?.code);
  const token = cleanString(body?.token);
  const error = cleanString(body?.error, 512);
  const errorDescription = cleanString(body?.errorDescription, 2048);
  if (!state || (!code && !token && !error)) {
    return NextResponse.json({ error: "Missing state or result" }, { status: 400 });
  }
  const map = store();
  prune(map);
  map.set(state, { code, token, error, errorDescription, at: Date.now() });
  return NextResponse.json({ ok: true });
}

export async function GET(request) {
  const { searchParams } = new URL(request.url);
  const state = cleanString(searchParams.get("state"), 512);
  if (!state) return NextResponse.json({ error: "Missing state" }, { status: 400 });
  const map = store();
  prune(map);
  const entry = map.get(state);
  if (!entry) return NextResponse.json({ pending: true });
  map.delete(state);
  return NextResponse.json({
    state,
    ...(entry.code ? { code: entry.code } : {}),
    ...(entry.token ? { token: entry.token } : {}),
    ...(entry.error ? { error: entry.error } : {}),
    ...(entry.errorDescription ? { errorDescription: entry.errorDescription } : {}),
  });
}
