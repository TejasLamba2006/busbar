// Fills a Busbar data directory through Busbar's own repos, or reads one back through them.
//   node scripts/busbar_migration_fixture.mjs fill <data dir> <work dir> <mock base url> [busbar checkout]
//   node scripts/busbar_migration_fixture.mjs read <data dir> <work dir> [busbar checkout]
// Prints one JSON document. Busbar's committed sources are copied into <work dir> first, so the checkout
// and ~/.busbar stay untouched. Used by scripts/busbar_migration_check.py.
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync } from "node:fs";
import { createRequire, registerHooks } from "node:module";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { symlinkSync } from "node:fs";

const [mode, dataDir, workArg, ...rest] = process.argv.slice(2);
const mockBase = mode === "fill" ? rest.shift() : null;
const checkout = resolve(rest[0] || join(homedir(), "Desktop/Source-Codes/busbar"));
const work = resolve(workArg);
const scratch = resolve(import.meta.dirname, "../.tmp") + "/";
for (const dir of [resolve(dataDir ?? ""), work]) {
  if (!`${dir}/`.startsWith(scratch)) throw new Error(`refusing to run: ${dir} is not inside ${scratch}`);
}
if (!existsSync(join(work, "src"))) {
  mkdirSync(work, { recursive: true });
  execFileSync("sh", ["-c", 'git -C "$1" archive HEAD package.json src open-sse | tar -x -C "$2"', "sh", checkout, work]);
  symlinkSync(join(checkout, "node_modules"), join(work, "node_modules"));
}
process.env.DATA_DIR = resolve(dataDir);
process.env.HOME = work;
const log = console.log;
console.log = console.error; // Busbar logs to stdout; the report must be the only stdout.

const file = (path) => [path, `${path}.js`, join(path, "index.js")].find((p) => /\.\w+$/.test(p) && existsSync(p));
registerHooks({
  resolve(specifier, context, next) {
    const path = specifier.startsWith("@/")
      ? join(work, "src", specifier.slice(2))
      : specifier.startsWith("open-sse")
        ? join(work, specifier)
        : specifier.startsWith(".") && context.parentURL?.startsWith("file:")
          ? decodeURIComponent(new URL(specifier, context.parentURL).pathname)
          : null;
    const found = path?.startsWith(work) && file(path);
    return found ? { url: pathToFileURL(found).href, shortCircuit: true } : next(specifier, context);
  },
});
const load = (path) => import(pathToFileURL(join(work, path)).href);
const repos = "src/lib/db/repos/";
const db = await load("src/lib/db/index.js");
const settingsRepo = await load(`${repos}settingsRepo.js`);
const activity = await load(`${repos}activityRepo.js`);
const kv = await load("src/lib/db/helpers/kvStore.js");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

async function fill() {
  const bcrypt = createRequire(join(work, "package.json"))("bcryptjs");
  await db.updateSettings({
    password: await bcrypt.hash("busbar-password-1", 4),
    comboStrategy: "round-robin",
    comboStickyRoundRobinLimit: 3,
    comboStrategies: {
      "fusion-combo": { fallbackStrategy: "fusion", judgeModel: "bbn/judge", fusionTuning: { minPanel: 2, stragglerGraceMs: 5000 } },
      "smart-combo": { fallbackStrategy: "smart", smartPolicy: "cheap", sessionSticky: false, confidenceThreshold: 0.6 },
    },
    providerStrategies: { openai: { fallbackStrategy: "round-robin", stickyRoundRobinLimit: 2, futureProviderField: [1, 2] } },
    quotaVisibility: { openai: { hidden: ["x"] } },
    capacityAdapter: { vision: { enabled: false, roundRobin: true, models: ["bbn/vision"] } },
    providerOverrides: { openai: { headers: { "x-busbar": "1" } } },
    webSearchRouteModel: "bbn/search",
    webSearchFallbackProvider: "exa",
    webFetchFallbackProvider: "firecrawl",
    claudeClassifierCompat: "on",
    cavemanEnabled: true,
    cavemanLevel: "ultra",
    ponytailEnabled: true,
    customPrompt: "be terse",
    customPromptEnabled: true,
    pxpipeMinChars: 12345,
    reaAllowEnabled: true,
    enableObservability: true,
    observabilityBatchSize: 1,
    observabilityMaxRecords: 50,
    tunnelDashboardAccess: true,
    outboundProxyEnabled: false, // Busbar would otherwise enable it because a URL is set, and the mock upstream would not be reachable
    outboundProxyUrl: "http://127.0.0.1:9",
    outboundNoProxy: "localhost",
    authMode: "password",
    oidcScopes: "openid email",
    claudeAutoPing: { enabled: true, cron: "*/5 * * * *" },
    futureBusbarSetting: { nested: { deep: [1, { a: null }] }, flag: true },
  });

  const node = await db.createProviderNode({
    id: "openai-compatible-chat-bbnode1", type: "openai-compatible", name: "Busbar Node", prefix: "bbn",
    apiType: "chat", baseUrl: mockBase, serviceKinds: ["llm", "embedding"],
  });
  await db.updateProviderNode(node.id, { futureNodeField: { a: 1 } });
  await db.createProviderNode({ id: "anthropic-compatible-bbnode2", type: "anthropic-compatible", name: "Claude Node", prefix: "bbc", baseUrl: "http://127.0.0.1:9" });

  const pool = await db.createProxyPool({ name: "pool", proxyUrl: "http://user:pw@127.0.0.1:9", strictProxy: true, type: "http" });
  await db.updateProxyPool(pool.id, { testStatus: "active", lastTestedAt: "2026-01-02T03:04:05.000Z", futurePoolField: 7 });
  await db.createProxyPool({ name: "pool2", proxyUrl: "socks5://127.0.0.1:9", isActive: false, type: "socks5" });

  const psd = { prefix: "bbn", apiType: "chat", baseUrl: mockBase, nodeName: "Busbar Node", maxConcurrent: 2, connectionProxyEnabled: false, connectionProxyUrl: "http://127.0.0.1:9", futurePsd: { x: [1] } };
  const apikey = await db.createProviderConnection({
    provider: node.id, authType: "apikey", name: "bb one", apiKey: "sk-bb-one", priority: 1, defaultModel: "m1",
    providerSpecificData: psd, globalPriority: 5, testStatus: "active", lastTested: "2026-01-01T00:00:00.000Z",
  });
  await db.updateProviderConnection(apikey.id, { futureTopLevel: { a: [1, 2, 3] }, consecutiveUseCount: 4, lastErrorType: "x", modelLock_other: "2099-01-01T00:00:00.000Z", backoffLevel: 2 });
  await db.createProviderConnection({ provider: node.id, authType: "apikey", name: "bb two", apiKey: "sk-bb-two", priority: 2, providerSpecificData: psd, isActive: false });
  await db.createProviderConnection({
    provider: "openai", authType: "apikey", name: "openai main", apiKey: "sk-openai", providerSpecificData: { maxConcurrent: 3, proxyPoolId: pool.id },
  });
  await db.createProviderConnection({
    provider: "claude", authType: "oauth", email: "Person@Example.com", name: "claude acct", accessToken: "at-1", refreshToken: "rt-1", expiresAt: "2099-01-01T00:00:00.000Z",
    idToken: "id-1", tokenType: "Bearer", scope: "a b", projectId: "p-1", expiresIn: 3600, lastRefreshAt: "2026-01-01T00:00:00.000Z",
    providerSpecificData: { organizationUuid: "o-1", plan: "max", extraUsage: { enabled: true } },
  });
  await db.createProviderConnection({ provider: "ollama-cloud", authType: "apikey", name: "ollama cloud", apiKey: "sk-ollama" });
  await db.createProviderConnection({ provider: "freepi", authType: "apikey", name: "free pi", apiKey: "sk-freepi" });
  await db.createProviderConnection({ provider: "github", authType: "oauth", email: "gh@example.com", accessToken: "gh-at", providerSpecificData: { githubLogin: "octo", githubEmail: "gh@example.com" } });

  await db.createCombo({ name: "my-combo", models: ["bbn/m1", "openai/gpt-4o"] });
  await db.createCombo({ name: "fusion-combo", models: ["bbn/m1", "bbn/judge"], kind: "llm" });
  await db.createCombo({ name: "media-combo", models: ["openai/dall-e-3"], kind: "image" });

  await db.setModelAlias("fast", "bbn/m1");
  await db.setModelAlias("slow", { provider: "openai", model: "gpt-4o" });
  await db.addCustomModel({ providerAlias: "bbn", id: "m1", name: "Model One", caps: { vision: true }, transport: "chat", upstreamModelId: "up-m1" });
  await db.addCustomModel({ providerAlias: "bbn", id: "emb", type: "embedding" });
  await db.upsertCustomModels({
    providerAlias: "openai", connectionId: "conn-x", fetchedAt: "2026-02-02T00:00:00.000Z", authoritative: true,
    models: [{ id: "gpt-future", displayName: "GPT Future", context_length: 1000, owned_by: "x" }],
  });
  await db.setMitmAliasAll("antigravity", { "gemini-3": "bbn/m1" });
  await db.setMitmAliasAll("copilot", { gpt: "openai/gpt-4o" });

  const keys = {};
  const mk = async (name, endpoints, options) => (keys[name] = (await db.createApiKey(name, "machine-1", endpoints, options)));
  await mk("plain", []);
  await mk("endpoints", ["chat", "/v1/models"]);
  await mk("restricted", [], { access: { restricted: true, allow: ["bbn/m1", "openai/*"] } });
  await mk("client", ["chat"], {
    clientEmail: "Client@Example.com", access: { restricted: true, allow: ["fast"] },
    tokenSaverSettings: { cavemanEnabled: true, cavemanLevel: "lite", futureKeySetting: { y: [1] } },
    limits: { maxBudgetUsd: 12.5, budgetResetPeriod: "monthly", maxRequestsPerMinute: 30 },
  });
  await mk("budget", [], { limits: { maxBudgetUsd: 1000, budgetResetPeriod: "total" } });
  await db.updateApiKey(keys.plain.id, { isActive: true });

  await db.disableModels("openai", ["gpt-4o-mini", "o1"]);
  await db.disableModels("bbn", ["m1"]);
  await db.disableModels("mmf", ["mimo-v2"]);
  await db.disableModels("openai", ["gpt-4o"], keys.client.id);
  await db.disableModels("claude", ["claude-haiku"], keys.restricted.id);

  await db.upsertModelCapabilityEvidence([
    { provider: "bbn", model: "m1", connectionId: apikey.id, capability: "text", outcome: "verified", checkedAt: "2026-03-01T00:00:00.000Z", latencyMs: 120, status: 200, evidence: { sample: "pong" }, probeVersion: 2 },
    { provider: "bbn", model: "m1", connectionId: apikey.id, capability: "vision", outcome: "unsupported", checkedAt: "2026-03-01T00:00:01.000Z", status: 400, evidence: { error: "no" }, probeVersion: 2 },
  ]);

  const usage = (extra) => ({
    provider: node.id, model: "m1", connectionId: apikey.id, apiKey: keys.client.key, endpoint: "/v1/chat/completions", status: "ok",
    tokens: { prompt_tokens: 1000, completion_tokens: 200, cached_tokens: 10 }, latency: { total: 900, ttft: 120 }, ...extra,
  });
  await db.saveRequestUsage(usage({ timestamp: "2026-04-01T10:00:00.000Z" }));
  await db.saveRequestUsage(usage({ timestamp: "2026-04-02T10:00:00.000Z", provider: "openai", model: "gpt-4o", status: "error", tokens: { input_tokens: 5, output_tokens: 1 } }));
  await db.saveRequestUsage(usage({ timestamp: "2026-04-02T11:00:00.000Z", apiKey: keys.budget.key, latency: undefined }));
  await db.updatePricing({ [node.id]: { m1: { input: 3, output: 15, cached: 0.3 } }, openai: { "gpt-4o": { input: 2.5, output: 10 } } });
  await db.saveRequestDetail({
    id: "detail-1", provider: node.id, model: "m1", connectionId: apikey.id, timestamp: "2026-04-01T10:00:00.000Z", status: "success",
    latency: { total: 900 }, tokens: { prompt_tokens: 1000 }, request: { messages: [{ role: "user", content: "hi" }], headers: { authorization: "x", "x-a": "b" } },
    providerRequest: { a: 1 }, providerResponse: { b: 2 }, response: { content: "pong" },
  });
  await db.saveRequestDetail({ id: "detail-2", provider: "openai", model: "gpt-4o", timestamp: "2026-04-02T10:00:00.000Z", status: "error", request: {}, response: { error: "boom" } });
  await sleep(500);

  await activity.insertActivity({ type: "key.created", actor: "master", target: "plain", summary: "Created key plain", meta: { id: keys.plain.id } });
  await activity.insertActivity({ type: "settings.updated", actor: "client:x@y.z", summary: "Updated settings", meta: null });

  const signatures = kv.makeKv("gemini_thought_signatures");
  await signatures.set("sig-1", { signature: "abc", family: "gemini", expiresAt: Date.now() + 1e9 });
  await kv.makeKv("busbarFutureScope").set("k", { v: [1, 2] });
  return {
    keys: Object.fromEntries(Object.entries(keys).map(([name, key]) => [name, { id: key.id, key: key.key }])),
    node: node.id, connection: apikey.id, pool: pool.id,
  };
}

async function read() {
  const connections = await db.getProviderConnections();
  const keys = await db.getApiKeys();
  const disabled = { global: await db.getDisabledModels() };
  for (const key of keys) disabled[key.id] = await db.getDisabledModels(key.id);
  return {
    settings: await db.getSettings(),
    providerConnections: connections,
    providerNodes: await db.getProviderNodes(),
    proxyPools: await db.getProxyPools(),
    apiKeys: keys,
    combos: await db.getCombos(),
    modelAliases: await db.getModelAliases(),
    customModels: await db.getCustomModels(),
    mitmAlias: await db.getMitmAlias(),
    pricing: await db.getManualPricing(),
    disabledModels: disabled,
    capabilityEvidence: await db.getModelCapabilityEvidence(),
    activity: (await activity.listActivity({ limit: 1000 })).events,
    requestDetails: await db.getRequestDetails({ pageSize: 1000 }).catch((error) => ({ error: String(error) })),
    usageHistory: await db.getUsageHistory(),
    export: await db.exportDb(),
  };
}

const out = mode === "fill" ? await fill() : await read();
log(JSON.stringify(out));
process.exit(0);
