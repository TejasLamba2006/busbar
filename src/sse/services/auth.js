import { getProviderConnections, getProviderConnectionById, getApiKeyById, getApiKeyByKey, validateApiKey, updateProviderConnection, getSettings, getProxyPools } from "@/lib/localDb";
import { resolveConnectionProxyConfig, pickProxyPoolId } from "@/lib/network/connectionProxy";
import { formatRetryAfter, checkFallbackError, isModelLockActive, buildModelLockUpdate, getEarliestModelLockUntil, MODEL_LOCK_PREFIX, MODEL_LOCK_ALL } from "open-sse/services/accountFallback.js";
import { MAX_RATE_LIMIT_COOLDOWN_MS } from "open-sse/config/errorConfig.js";
import { resolveProviderId, FREE_PROVIDERS } from "@/shared/constants/providers.js";
import { getAntigravityQuotaCache, getAntigravityModelQuota } from "./antigravityQuota.js";
import { recoverCodexRateLimitLocks } from "./codexQuotaRecovery.js";
import { recoverClaudeRateLimitLocks, isClaudeUsageAvailable } from "./claudeQuotaRecovery.js";
import * as log from "../utils/logger.js";
import { isClaudeExtraUsageAllowed, isClaudeExtraUsageState } from "@/lib/providers/claudeExtraUsage.js";
import { getAccountActiveRequestCount } from "@/lib/usageDb";

// Providers whose usage endpoint can prove an upstream rate limit was reset early.
const RATE_LIMIT_RECOVERY = {
  codex: recoverCodexRateLimitLocks,
  claude: recoverClaudeRateLimitLocks,
};

// Mutex to prevent race conditions during account selection
let selectionMutex = Promise.resolve();

// Drop accounts at their maxConcurrent cap; keep all if every account is full.
// ponytail: pending count is per-process (global), fine for single-instance gateway.
export function skipFullAccounts(connections) {
  if (!Array.isArray(connections) || connections.length <= 1) return connections;
  const open = connections.filter((c) => {
    const cap = Number(c?.maxConcurrent ?? c?.providerSpecificData?.maxConcurrent);
    if (!Number.isFinite(cap) || cap <= 0) return true;
    return getAccountActiveRequestCount(c.id) < cap;
  });
  return open.length > 0 ? open : connections;
}

const GITHUB_MONTHLY_USAGE_LIMIT = "you've reached your additional usage limit for your plan";

function toProxyOptionCandidate(resolvedProxy) {
  return {
    connectionProxyEnabled: resolvedProxy.connectionProxyEnabled === true,
    connectionProxyUrl: resolvedProxy.connectionProxyUrl || "",
    connectionNoProxy: resolvedProxy.connectionNoProxy || "",
    strictProxy: resolvedProxy.strictProxy === true,
    vercelRelayUrl: resolvedProxy.vercelRelayUrl || "",
    proxyType: resolvedProxy.proxyPool?.type || (resolvedProxy.source === "local" ? "local" : ""),
    proxyPoolId: resolvedProxy.proxyPoolId || null,
  };
}

async function buildRotatedProxyWithCandidates(basePsd, rotateMode, stateKey) {
  const psd = { ...(basePsd || {}) };
  const pools = await getProxyPools({ isActive: true });
  const allUsable = pools.filter((pool) => pool.proxyUrl || pool.type === "local");
  const nonVercel = allUsable.filter((pool) => pool.type !== "vercel");
  // Prefer non-Vercel pools (Cloudflare Worker / This PC Direct) when available so
  // long-running reasoning streams do not hit Vercel's 60s FUNCTION_INVOCATION_TIMEOUT.
  const primaryPoolList = nonVercel.length > 0 ? nonVercel : allUsable;
  const usableIds = primaryPoolList.map((pool) => pool.id);
  const pickedId = pickProxyPoolId(usableIds, rotateMode, stateKey) || "";
  psd.proxyPoolId = pickedId;
  const primary = await resolveConnectionProxyConfig(psd);
  const candidates = [];
  for (const altPool of allUsable) {
    if (altPool.id === pickedId) continue;
    const altResolved = await resolveConnectionProxyConfig({ ...psd, proxyPoolId: altPool.id });
    candidates.push(toProxyOptionCandidate(altResolved));
  }
  primary.proxyPoolCandidates = candidates;
  return primary;
}

function credentialsFromConnection(connection, resolvedProxy) {
  return {
    authType: connection.authType,
    apiKey: connection.apiKey,
    accessToken: connection.accessToken,
    refreshToken: connection.refreshToken,
    idToken: connection.idToken,
    expiresAt: connection.expiresAt,
    expiresIn: connection.expiresIn,
    lastRefreshAt: connection.lastRefreshAt,
    projectId: connection.projectId,
    connectionName: connection.displayName || connection.name || connection.email || connection.id,
    copilotToken: connection.providerSpecificData?.copilotToken,
    providerSpecificData: {
      ...(connection.providerSpecificData || {}),
      connectionProxyEnabled: resolvedProxy.connectionProxyEnabled,
      connectionProxyUrl: resolvedProxy.connectionProxyUrl,
      connectionNoProxy: resolvedProxy.connectionNoProxy,
      connectionProxyPoolId: resolvedProxy.proxyPoolId || null,
      connectionProxyType: resolvedProxy.proxyPool?.type || (resolvedProxy.source === "local" ? "local" : ""),
      strictProxy: resolvedProxy.strictProxy === true,
      vercelRelayUrl: resolvedProxy.vercelRelayUrl || "",
      proxyPoolCandidates: resolvedProxy.proxyPoolCandidates || [],
    },
    connectionId: connection.id,
    testStatus: connection.testStatus,
    lastError: connection.lastError,
    _connection: connection,
  };
}

function githubMonthlyResetMs(status, errorText, provider) {
  const providerId = resolveProviderId(provider);
  const text = String(errorText || "");
  if (providerId === "github" && Number(status) === 402 && text.toLowerCase().includes(GITHUB_MONTHLY_USAGE_LIMIT)) {
    const now = new Date();
    return Date.UTC(now.getUTCFullYear(), now.getUTCMonth() + 1, 1);
  }
  // FreePi 429 hourly_ceiling includes "Back in 52 min" — lock until that window resets
  // instead of a 2s backoff that spams 429s every few seconds.
  if (providerId === "freepi" && Number(status) === 429) {
    const m = text.match(/Back in (\d+)\s*min/i);
    if (m) return Date.now() + Number(m[1]) * 60 * 1000;
  }
  return null;
}

async function resolveNoAuthProxy(providerId) {
  const settings = await getSettings();
  const override = (settings.providerStrategies || {})[providerId] || {};
  const strategy = override.rotateStrategy || "none";
  const poolId = override.proxyPoolId || null;
  if (strategy !== "none") {
    return buildRotatedProxyWithCandidates({}, strategy, providerId);
  }
  return resolveConnectionProxyConfig({ proxyPoolId: poolId || "" });
}

/**
 * Get provider credentials from localDb
 * Filters out unavailable accounts and returns the selected account based on strategy
 * @param {string} provider - Provider name
 * @param {Set<string>|string|null} excludeConnectionIds - Connection ID(s) to exclude (for retry with next account)
 * @param {string|null} model - Model name for per-model rate limit filtering
 */
export async function getProviderCredentialsById(provider, connectionId) {
  const providerId = resolveProviderId(provider);
  if (connectionId === "noauth" && FREE_PROVIDERS[providerId]?.noAuth) {
    const resolvedProxy = await resolveNoAuthProxy(providerId);
    return credentialsFromConnection({
      id: "noauth",
      provider: providerId,
      authType: "none",
      name: "Public",
      isActive: true,
      accessToken: "public",
      providerSpecificData: {},
    }, resolvedProxy);
  }

  const connection = await getProviderConnectionById(connectionId);
  if (!connection || connection.isActive === false || resolveProviderId(connection.provider) !== providerId) return null;
  const psd = { ...(connection.providerSpecificData || {}) };
  let resolvedProxy;
  if (psd.proxyPoolId === "__rotate_random__" || psd.proxyPoolId === "__rotate_rr__") {
    resolvedProxy = await buildRotatedProxyWithCandidates(
      psd,
      psd.proxyPoolId === "__rotate_rr__" ? "round-robin" : "random",
      `${providerId}:${connection.id}`
    );
  } else {
    resolvedProxy = await resolveConnectionProxyConfig(psd);
  }
  return credentialsFromConnection(connection, resolvedProxy);
}

export async function getProviderCredentials(provider, excludeConnectionIds = null, model = null, options = {}) {
  const credentials = await selectProviderCredentials(provider, excludeConnectionIds, model, options);
  const providerId = resolveProviderId(provider);
  const recoverRateLimitLocks = RATE_LIMIT_RECOVERY[providerId];
  if (!recoverRateLimitLocks) return credentials;

  // A Codex or Claude usage limit can be reset outside 9router (for example a
  // reset credit/grant consumed in the vendor app). The model lock only stores
  // the old reset deadline, so ask the live usage endpoint whether it still holds.
  // While another account serves the request, probe the locked ones in the
  // background (throttled per connection) so a reset is picked up without delay.
  if (!credentials?.allRateLimited) {
    recoverRateLimitLocks(providerId, model);
    return credentials;
  }

  // Every account is locked: wait for the probe, then select again.
  if (!await recoverRateLimitLocks(providerId, model)) return credentials;
  return selectProviderCredentials(provider, excludeConnectionIds, model, options);
}

async function selectProviderCredentials(provider, excludeConnectionIds = null, model = null, options = {}) {
  // Normalize to Set for consistent handling
  const excludeSet = excludeConnectionIds instanceof Set
    ? excludeConnectionIds
    : (excludeConnectionIds ? new Set([excludeConnectionIds]) : new Set());
  const preferredConnectionId = options?.preferredConnectionId || null;
  const requestedModel = options?.requestedModel || model;
  // Acquire mutex to prevent race conditions
  const currentMutex = selectionMutex;
  let resolveMutex;
  selectionMutex = new Promise(resolve => { resolveMutex = resolve; });

  try {
    await currentMutex;

    // Resolve alias to provider ID (e.g., "kc" -> "kilocode")
    const providerId = resolveProviderId(provider);
    let clientKeyRecord = options?.clientKeyRecord || null;
    if (!clientKeyRecord && options?.clientKeyId) clientKeyRecord = await getApiKeyById(options.clientKeyId);
    if (!clientKeyRecord && options?.apiKey) {
      const keyRecord = await getApiKeyByKey(options.apiKey);
      if (keyRecord?.clientEmail) clientKeyRecord = keyRecord;
    }
    const clientKeyId = options?.clientKeyId || clientKeyRecord?.id || null;

    // Inject a virtual connection for no-auth free providers only when this key may use it.
    if (
      FREE_PROVIDERS[providerId]?.noAuth
      && (!clientKeyId || !clientKeyRecord?.access?.restricted
        || (clientKeyRecord.access.allow || []).some((entry) => resolveProviderId(String(entry).split("/", 1)[0]) === providerId))
    ) {
      const resolvedProxy = await resolveNoAuthProxy(providerId);
      return {
        id: "noauth",
        connectionName: "Public",
        isActive: true,
        accessToken: "public",
        providerSpecificData: {
          connectionProxyEnabled: resolvedProxy.connectionProxyEnabled,
          connectionProxyUrl: resolvedProxy.connectionProxyUrl,
          connectionNoProxy: resolvedProxy.connectionNoProxy,
          connectionProxyPoolId: resolvedProxy.proxyPoolId || null,
          connectionProxyType: resolvedProxy.proxyPool?.type || (resolvedProxy.source === "local" ? "local" : ""),
          vercelRelayUrl: resolvedProxy.vercelRelayUrl || "",
          strictProxy: resolvedProxy.strictProxy === true,
          proxyPoolCandidates: resolvedProxy.proxyPoolCandidates || [],
        },
      };
    }

    const allConnections = await getProviderConnections({ provider: providerId });
    const connections = clientKeyId
      ? allConnections.filter((c) =>
          c.providerSpecificData?.ownerKeyId === clientKeyId
          && c.providerSpecificData?.clientActive !== false
        )
      : allConnections.filter((c) => c.isActive !== false);
    log.debug("AUTH", `${provider} | total connections: ${connections.length}, excludeIds: ${excludeSet.size > 0 ? [...excludeSet].join(",") : "none"}, model: ${model || "any"}`);

    if (connections.length === 0) {
      log.warn("AUTH", `No credentials for ${provider}`);
      return null;
    }

    // Antigravity quota cache is lazy: only populated after that account returns 409/429.
    const isAntigravity = providerId === "antigravity";
    const antigravityQuotaCache = isAntigravity && model ? getAntigravityQuotaCache() : null;

    // Filter out model-locked, excluded, and account-wide cooldowns.
    const availableConnections = connections.filter(c => {
      if (excludeSet.has(c.id)) return false;
      if (isModelLockActive(c, model)) return false;
      if (
        c.rateLimitedUntil
        && new Date(c.rateLimitedUntil).getTime() > Date.now()
        && !(isClaudeExtraUsageState(c) && isClaudeExtraUsageAllowed(providerId, c.providerSpecificData))
      ) return false;
      const enabled = c.providerSpecificData?.enabledModels;
      if (providerId === "codex" && Array.isArray(enabled) && enabled.length && requestedModel && !enabled.includes(requestedModel)) return false;
      // Antigravity: skip if live quota exhausted for this model
      if (isAntigravity && model && antigravityQuotaCache) {
        const connQuotas = antigravityQuotaCache.get(c.id);
        const quota = getAntigravityModelQuota(connQuotas, model) || connQuotas?.[model];
        if (quota && quota.remainingPercentage <= 0 && quota.resetAt && new Date(quota.resetAt).getTime() > Date.now()) {
          const account = c.id?.slice(0, 8) || "unknown";
          log.info("AG_QUOTA", `${account} | CACHE_BLOCK ${model} — skip upstream until ${quota.resetAt}`);
          return false;
        }
      }
      return true;
    });

    log.debug("AUTH", `${provider} | available: ${availableConnections.length}/${connections.length}`);
    connections.forEach(c => {
      const excluded = excludeSet.has(c.id);
      const locked = isModelLockActive(c, model);
      if (excluded || locked) {
        const lockUntil = getEarliestModelLockUntil(c);
        log.debug("AUTH", `  → ${c.id?.slice(0, 8)} | ${excluded ? "excluded" : ""} ${locked ? `modelLocked(${model}) until ${lockUntil}` : ""}`);
      }
    });

    if (availableConnections.length === 0) {
      // Find earliest persistent lock or lazy Antigravity quota-cache reset for retry timing.
      const lockedConns = connections.filter(c => isModelLockActive(c, model));
      const expiries = lockedConns.map(c => getEarliestModelLockUntil(c)).filter(Boolean);
      if (isAntigravity && model && antigravityQuotaCache) {
        connections.forEach((c) => {
          const connQuotas = antigravityQuotaCache.get(c.id);
          const quota = getAntigravityModelQuota(connQuotas, model) || connQuotas?.[model];
          const resetAt = quota?.resetAt;
          if (resetAt && new Date(resetAt).getTime() > Date.now()) expiries.push(resetAt);
        });
      }
      const earliest = expiries.sort()[0] || null;
      if (earliest) {
        const earliestConn = lockedConns[0];
        log.warn("AUTH", `${provider} | all ${connections.length} accounts locked for ${model || "all"} (${formatRetryAfter(earliest)}) | lastError=${earliestConn?.lastError?.slice(0, 50)}`);
        return {
          allRateLimited: true,
          retryAfter: earliest,
          retryAfterHuman: formatRetryAfter(earliest),
          lastError: earliestConn?.lastError || null,
          lastErrorCode: earliestConn?.errorCode || null
        };
      }
      log.warn("AUTH", `${provider} | all ${connections.length} accounts unavailable`);
      return null;
    }

    const settings = await getSettings();
    // Per-provider strategy overrides global setting
    const providerOverride = (settings.providerStrategies || {})[providerId] || {};
    const strategy = providerOverride.fallbackStrategy || settings.fallbackStrategy || "fill-first";

    let connection;
    // Pin to preferred connection if specified and available
    if (preferredConnectionId) {
      connection = availableConnections.find((c) => c.id === preferredConnectionId);
      if (connection) {
        log.info("AUTH", `${provider} | pinned to ${connection.id?.slice(0, 8)} (${connection.name || connection.email || "unnamed"})`);
      }
    }
    const candidateConnections = skipFullAccounts(availableConnections);
    if (connection) {
      // skip strategy
    } else if (strategy === "round-robin") {
      const stickyLimit = providerOverride.stickyRoundRobinLimit || settings.stickyRoundRobinLimit || 3;

      // Sort by lastUsed (most recent first) to find current candidate
      const byRecency = [...candidateConnections].sort((a, b) => {
        if (!a.lastUsedAt && !b.lastUsedAt) return (a.priority || 999) - (b.priority || 999);
        if (!a.lastUsedAt) return 1;
        if (!b.lastUsedAt) return -1;
        return new Date(b.lastUsedAt) - new Date(a.lastUsedAt);
      });

      const current = byRecency[0];
      const currentCount = current?.consecutiveUseCount || 0;

      if (current && current.lastUsedAt && currentCount < stickyLimit) {
        // Stay with current account
        connection = current;
        // Update lastUsedAt and increment count (await to ensure persistence)
        await updateProviderConnection(connection.id, {
          lastUsedAt: new Date().toISOString(),
          consecutiveUseCount: (connection.consecutiveUseCount || 0) + 1
        });
      } else {
        // Pick the least recently used (excluding current if possible)
        const sortedByOldest = [...candidateConnections].sort((a, b) => {
          if (!a.lastUsedAt && !b.lastUsedAt) return (a.priority || 999) - (b.priority || 999);
          if (!a.lastUsedAt) return -1;
          if (!b.lastUsedAt) return 1;
          return new Date(a.lastUsedAt) - new Date(b.lastUsedAt);
        });

        connection = sortedByOldest[0];

        // Update lastUsedAt and reset count to 1 (await to ensure persistence)
        await updateProviderConnection(connection.id, {
          lastUsedAt: new Date().toISOString(),
          consecutiveUseCount: 1
        });
      }
    } else {
      // Default: fill-first (already sorted by priority in getProviderConnections)
      connection = candidateConnections[0];
    }

    const psd = { ...(connection.providerSpecificData || {}) };
    const rotateMode = psd.proxyPoolId === "__rotate_random__" ? "random"
      : psd.proxyPoolId === "__rotate_rr__" ? "round-robin"
      : (providerOverride.rotateStrategy && providerOverride.rotateStrategy !== "none" ? providerOverride.rotateStrategy : null);
    const resolvedProxy = rotateMode
      ? await buildRotatedProxyWithCandidates(psd, rotateMode, `${providerId}:${connection.id}`)
      : await resolveConnectionProxyConfig(psd);

    // Eligible accounts left for this request: executors use it to tell whether an
    // in-stream overload can still fail over to another account.
    return { ...credentialsFromConnection(connection, resolvedProxy), availableAccountCount: availableConnections.length };
  } finally {
    if (resolveMutex) resolveMutex();
  }
}

/**
 * Mark account+model as unavailable — locks modelLock_${model} in DB.
 * All errors (429, 401, 5xx, etc.) lock per model, not per account.
 * @param {string} connectionId
 * @param {number} status - HTTP status code from upstream
 * @param {string} errorText
 * @param {string|null} provider
 * @param {string|null} model - The specific model that triggered the error
 * @returns {{ shouldFallback: boolean, cooldownMs: number }}
 */
export async function markAccountUnavailable(connectionId, status, errorText, provider = null, model = null, resetsAtMs = null) {
  if (!connectionId || connectionId === "noauth") return { shouldFallback: false, cooldownMs: 0 };
  if (
    Number(status) === 499 ||
    ((Number(status) === 502 || Number(status) === 504) &&
      /FUNCTION_INVOCATION_TIMEOUT|An error occurred with your deployment|DEPLOYMENT_|fetch connect timeout|stream_terminated|\bterminated\b|other side closed|socket hang up|ECONNRESET|UND_ERR_SOCKET|zero usable content|returned an empty stream|dropped before first output/i.test(String(errorText || "")))
  ) {
    log.warn("AUTH", `Skipping account lock for ${connectionId.slice(0, 8)}: transient transport/stream drop (${status})`);
    return { shouldFallback: true, cooldownMs: 0 };
  }
  // Only the user viewing an ad clears this: no cooldown and no next-account retry.
  if (provider === "freepi" && Number(status) === 403 && /ads_required/.test(String(errorText))) {
    return { shouldFallback: false, cooldownMs: 0 };
  }
  const connections = await getProviderConnections({ provider });
  const conn = connections.find(c => c.id === connectionId);
  const backoffLevel = conn?.backoffLevel || 0;

  // GitHub premium-request exhaustion is account-wide until the next UTC month.
  const githubResetAtMs = githubMonthlyResetMs(status, errorText, provider);

  // Provider-specific precise cooldown (e.g. codex usage_limit_reached resets_at) overrides backoff
  let shouldFallback, cooldownMs, newBackoffLevel;
  if (githubResetAtMs) {
    shouldFallback = true;
    cooldownMs = githubResetAtMs - Date.now();
    newBackoffLevel = 0;
  } else if (resetsAtMs && resetsAtMs > Date.now()) {
    shouldFallback = true;
    // Antigravity quota API provides exact per-model resetAt. Do not truncate it.
    cooldownMs = resolveProviderId(provider) === "antigravity"
      ? resetsAtMs - Date.now()
      : Math.min(resetsAtMs - Date.now(), MAX_RATE_LIMIT_COOLDOWN_MS);
    newBackoffLevel = 0;
  } else {
    ({ shouldFallback, cooldownMs, newBackoffLevel } = checkFallbackError(status, errorText, backoffLevel, resolveProviderId(provider)));
  }
  if (!shouldFallback) return { shouldFallback: false, cooldownMs: 0 };

  const reason = typeof errorText === "string" ? errorText.slice(0, 200) : "Provider error";
  const lockUpdate = buildModelLockUpdate(githubResetAtMs ? null : model, cooldownMs);

  await updateProviderConnection(connectionId, {
    ...lockUpdate,
    testStatus: "unavailable",
    lastError: reason,
    errorCode: status,
    lastErrorAt: new Date().toISOString(),
    backoffLevel: newBackoffLevel ?? backoffLevel
  });

  const lockKey = Object.keys(lockUpdate)[0];
  const connName = conn?.displayName || conn?.name || conn?.email || connectionId.slice(0, 8);
  log.warn("AUTH", `${connName} locked ${lockKey} for ${Math.round(cooldownMs / 1000)}s [${status}]`);
  import("@/lib/activity.js").then((m) => m.recordSystemActivity({
    type: "account.cooldown",
    target: `${provider || "?"}/${connName}`,
    summary: `${provider || "account"} "${connName}" paused${model ? " for " + model : ""} for ${Math.round(cooldownMs / 1000)}s [${status}]: ${m.briefError(reason, 120)}`,
    meta: { status, provider: provider || null, model: model || null, cooldownSec: Math.round(cooldownMs / 1000) },
    dedupeKey: `ac|${connectionId}|${model || ""}|${status}`,
  })).catch(() => {});

  if (provider && status && reason) {
    console.error(`❌ ${provider} [${status}]: ${reason}`);
  }

  return { shouldFallback: true, cooldownMs };
}

/**
 * Clear account error status on successful request.
 * - Clears modelLock_${model} (the model that just succeeded)
 * - Lazy-cleans any other expired modelLock_* keys
 * - Resets error state only if no active locks remain
 * @param {string} connectionId
 * @param {object} currentConnection - credentials object (has _connection) or raw connection
 * @param {string|null} model - model that succeeded
 */
export async function clearAccountError(connectionId, currentConnection, model = null) {
  if (!connectionId || connectionId === "noauth") return;
  const conn = currentConnection._connection || currentConnection;
  const now = Date.now();
  const allLockKeys = Object.keys(conn).filter(k => k.startsWith("modelLock_"));

  if (isClaudeExtraUsageState(conn)) return;
  if (!conn.testStatus && !conn.lastError && allLockKeys.length === 0) return;

  // Keys to clear: current model's lock + all expired locks
  const keysToClear = allLockKeys.filter(k => {
    if (model && k === `modelLock_${model}`) return true; // succeeded model
    if (model && k === "modelLock___all") return true;    // account-level lock
    const expiry = conn[k];
    return expiry && new Date(expiry).getTime() <= now;   // expired
  });

  if (keysToClear.length === 0 && conn.testStatus !== "unavailable" && !conn.lastError) return;

  // Check if any active locks remain after clearing
  const remainingActiveLocks = allLockKeys.filter(k => {
    if (keysToClear.includes(k)) return false;
    const expiry = conn[k];
    return expiry && new Date(expiry).getTime() > now;
  });

  const clearObj = Object.fromEntries(keysToClear.map(k => [k, null]));

  // Only reset error state if no active locks remain
  if (remainingActiveLocks.length === 0) {
    Object.assign(clearObj, {
      testStatus: "active",
      lastError: null,
      errorCode: null,
      lastErrorAt: null,
      backoffLevel: 0
    });
  }

  await updateProviderConnection(connectionId, clearObj);
}

const RATE_LIMIT_STATUS = 429;

function getWindowRemainingPercent(window) {
  if (!window || typeof window !== "object" || window.unlimited) return null;
  if (typeof window.remainingPercentage === "number") return window.remainingPercentage;
  const total = Number(window.total);
  const used = Number(window.used);
  if (total > 0 && Number.isFinite(used)) return ((total - used) / total) * 100;
  return null;
}

/** True only when the usage read measured at least one window and none is exhausted. */
function hasQuotaCapacity(quotas) {
  const measured = Object.values(quotas || {}).map(getWindowRemainingPercent).filter((v) => v !== null);
  return measured.length > 0 && measured.every((v) => v > 0);
}

/** Whether a usage read proves the upstream limit behind this lock key is free again. */
function isLockReleasedByUsage(provider, usage, lockKey) {
  if (provider === "codex") return usage.limitReached === false;
  if (provider === "claude") {
    const model = lockKey === MODEL_LOCK_ALL ? null : lockKey.slice(MODEL_LOCK_PREFIX.length);
    return isClaudeUsageAvailable(usage, model);
  }
  return hasQuotaCapacity(usage.quotas);
}

/**
 * Unlock a 429-limited account when a usage read shows its quota is available again
 * (reset or quota bought outside 9router). Other errors (401/403/5xx) are left alone.
 * @param {string} connectionId
 * @param {object} usage - result of getUsageForProvider
 * @param {number} readStartedAt - ms timestamp taken before the usage read
 * @returns {Promise<boolean>} true when the account was unlocked
 */
export async function releaseRateLimitFromUsage(connectionId, usage, readStartedAt) {
  if (!usage?.quotas || usage.message) return false;
  // Re-read: a fresh 429 may have landed while usage was in flight.
  const conn = await getProviderConnectionById(connectionId);
  if (!conn || Number(conn.errorCode) !== RATE_LIMIT_STATUS) return false;
  if (new Date(conn.lastErrorAt).getTime() > readStartedAt) return false;

  const now = Date.now();
  const lockKeys = Object.keys(conn).filter((k) => k.startsWith(MODEL_LOCK_PREFIX) && conn[k]);
  const activeLocks = lockKeys.filter((k) => new Date(conn[k]).getTime() > now);
  let released;
  if (activeLocks.length) {
    released = activeLocks.filter((k) => isLockReleasedByUsage(conn.provider, usage, k));
    if (released.length === 0) return false;
  } else {
    // Locks already expired but the 429 status stayed: clear it only when usage proves capacity.
    if (!isLockReleasedByUsage(conn.provider, usage, MODEL_LOCK_ALL)) return false;
    released = [];
  }

  // Clear the released locks plus any expired ones.
  const update = Object.fromEntries(lockKeys
    .filter((k) => released.includes(k) || !activeLocks.includes(k))
    .map((k) => [k, null]));
  if (released.length === activeLocks.length) {
    Object.assign(update, { testStatus: "active", lastError: null, errorCode: null, lastErrorAt: null, backoffLevel: 0 });
  }
  await updateProviderConnection(conn.id, update);
  log.info("AUTH", `${conn.provider} | usage shows quota available, released ${released.length || "stale"} 429 lock(s) for ${conn.id?.slice(0, 8)}`);
  return true;
}

/**
 * Extract API key from request headers
 */
export function extractApiKey(request) {
  // Check Authorization header first
  const authHeader = request.headers.get("Authorization");
  if (authHeader?.startsWith("Bearer ")) {
    return authHeader.slice(7);
  }

  // Check Anthropic x-api-key header
  const xApiKey = request.headers.get("x-api-key");
  if (xApiKey) {
    return xApiKey;
  }

  return null;
}

/**
 * Validate API key (optional - for local use can skip)
 */
export async function isValidApiKey(apiKey) {
  if (!apiKey) return false;
  return await validateApiKey(apiKey);
}
