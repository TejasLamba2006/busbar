// Writes the Busbar providers the Rust registry lacks, from Busbar's committed registry and its own code:
//   crates/busbar-providers/src/registry/busbar_data.rs            registry rows, aliases, model lists
//   crates/busbar-providers/tests/fixtures/busbar_provider_golden.json   URL, auth and headers Busbar builds for a chat request
//   node scripts/busbar_providers.mjs <busbar checkout>      (or set BUSBAR_REPO)
// Prints the collisions, the providers left out and the Busbar fields with no Rust counterpart.
// Busbar's committed sources are copied out first, so the checkout and ~/.busbar stay untouched.
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const root = resolve(import.meta.dirname, "..");
const source = process.argv[2] || process.env.BUSBAR_REPO;
if (!source) throw new Error("name the Busbar checkout: node scripts/busbar_providers.mjs <path>, or set BUSBAR_REPO");
const checkout = resolve(source);
mkdirSync(join(root, ".tmp"), { recursive: true });
const work = mkdtempSync(join(root, ".tmp/busbar-providers-"));
process.on("exit", () => rmSync(work, { recursive: true, force: true }));
execFileSync("sh", ["-c", 'git -C "$1" archive HEAD package.json src open-sse | tar -x -C "$2"', "sh", checkout, work]);
symlinkSync(join(checkout, "node_modules"), join(work, "node_modules"));
// Busbar opens its data directory on import: both point into .tmp, never at ~/.busbar or ~/.9router.
process.env.DATA_DIR = join(work, "data");
process.env.HOME = work;

// Loaded as CommonJS through these hooks it has no named export, and the machine id is not needed here.
writeFileSync(join(work, "machine-id-stub.mjs"), "export const machineIdSync = () => 'stub';\n");
const file = (path) => [path, `${path}.js`, join(path, "index.js")].find((p) => /\.\w+$/.test(p) && existsSync(p));
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "node-machine-id") return { url: pathToFileURL(join(work, "machine-id-stub.mjs")).href, shortCircuit: true };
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
const REGISTRY = (await load("open-sse/providers/registry/index.js")).default;
const { DefaultExecutor } = await load("open-sse/executors/default.js");
const { hasSpecializedExecutor } = await load("open-sse/executors/index.js");
const { PROVIDER_CAPABILITIES } = await load("open-sse/providers/capabilities.js");
const { PROVIDER_PRICING } = await load("open-sse/providers/pricing.js");

// ---- what the Rust registry already owns -----------------------------------------------------
const crate = join(root, "crates/busbar-providers");
const rust = (path) => readFileSync(join(crate, "src", path), "utf8");
const rustIds = new Set([...rust("registry/known_data.rs").matchAll(/^    \(\n        "([^"]+)",\n        ProviderConfig \{/gm)].map((m) => m[1]));
if (rustIds.size < 100) throw new Error("could not read the Rust provider ids");
const pairs = (text) => [...text.matchAll(/\("([^"]+)", "([^"]+)"\)/g)].map((m) => [m[1], m[2]]);
const [aliasTable, registryAliasTable] = rust("registry/alias_data.rs").split("pub(super) static REGISTRY_ALIASES");
// token -> what it already means in Rust (alias tables, the model-catalog copies of them, catalog keys)
const reserved = new Map();
for (const [token, id] of pairs(aliasTable)) reserved.set(token, `alias of ${id}`);
for (const [id, prefix] of pairs(registryAliasTable)) reserved.set(prefix, `published prefix of ${id}`);
for (const [token, id] of Object.entries(JSON.parse(rust("provider_aliases.json")))) reserved.set(token, `alias of ${id}`);
for (const [id, prefix] of Object.entries(JSON.parse(rust("registry_aliases.json")))) reserved.set(prefix, `published prefix of ${id}`);
for (const key of Object.keys(JSON.parse(rust("provider_models.json")))) if (!reserved.has(key)) reserved.set(key, "model catalog key");

// ---- classification -------------------------------------------------------------------------
const PROBE = "sk-probe-0000";
const CATEGORY = { apikey: "ApiKey", freeTier: "FreeTier", free: "Free", oauth: "OAuth", webCookie: "WebCookie", custom: "Custom" };
const AUTH_TYPE = { apikey: "ApiKey", cookie: "Cookie", none: "None", oauth: "OAuth" };
const AUTH_MODE = { apikey: "ApiKey", oauth: "OAuth" };
const FETCHER = { openai: "Openai", anthropic: "Anthropic" };
// Kinds the Rust server serves for a registered provider; the rest need a handler that does not exist here.
const SERVED_KINDS = { llm: "Llm", systemone: "Systemone", stt: "Stt" };
const BLOCKING_TRANSPORT = ["baseUrls", "forceStream", "quirks", "chatPath", "executor", "reasoningInject", "thinkingFormat",
  "cliVersion", "apiClient", "clientVersion", "tokenAuth", "copilot", "noAuth", "authType", "authUrl", "responsesUrl", "messagesUrl"];

const leftOut = [];
const collisions = [];
const present = [];
const generated = [];

// Providers with a hand-written Rust executor (crates/busbar-executor); their registry row is still generated.
const RUST_EXECUTOR = new Set(["perch"]);
// Providers taken out of this product although Busbar still lists them.
const REMOVED = { utim: "UTIM Playground does not work" };
// Providers Busbar serves from a real browser page: Rust has no browser to drive.
const BROWSER_ONLY = {
  "chatgpt-web": "serves image only (its chat is parked) and drives a logged-in chatgpt.com page that solves Sentinel and proof of work; Rust has no browser",
  "muse-web": "serves image and video only, by Playwright automation of the muse.ai page; Rust has no browser",
  "qwen-web": "needs a real Chrome page for Aliyun's Baxia anti-bot token on every call; Rust has no browser",
};
const sortedHeaders = (headers) => headers.filter(([name]) => name.toLowerCase() !== "anthropic-version")
  .map(([name, value]) => [name.toLowerCase(), value]).sort(([a], [b]) => (a < b ? -1 : 1));

// What Busbar's DefaultExecutor sends for one wire of a provider: `lane` is a transports[] entry, none = the default transport.
function wireRequest(entry, lane) {
  const transport = lane ?? entry.transport;
  const format = transport.format || "openai";
  const executor = new DefaultExecutor(entry.id);
  const credentials = { apiKey: PROBE, providerSpecificData: { accountId: "{accountId}" }, ...(lane ? { runtimeTransport: lane } : {}) };
  const url = executor.buildUrl("probe-model", false, 0, credentials);
  const built = executor.buildHeaders(credentials, false, url, "probe-model");
  if (JSON.stringify(built) !== JSON.stringify(executor.buildHeaders(credentials, false, url, "probe-model"))) {
    return { reason: "request headers change per request" };
  }
  const auth = transport.auth ?? (format === "claude" ? { combined: true, header: "x-api-key", scheme: "raw" } : { combined: true, header: "Authorization", scheme: "bearer" });
  if (!auth.combined || auth.hooks?.length) return { reason: "credential header is computed per request" };
  const authValue = auth.scheme === "bearer" ? `Bearer ${PROBE}` : PROBE;
  if (built[auth.header] !== authValue) return { reason: `auth header ${auth.header} is not what Busbar's executor sends` };
  if (/\{(?!accountId\})/.test(url)) return { reason: `base URL ${url} has a placeholder Rust does not fill` };
  // busbar-chat adds anthropic-version itself on a Messages lane.
  const headers = Object.entries(built).filter(([name]) => name !== auth.header && name.toLowerCase() !== "content-type" && !(format === "claude" && name.toLowerCase() === "anthropic-version"));
  return { format, url, auth, authValue, headers };
}

function chatTransport(entry) {
  const transport = entry.transport;
  const lanes = entry.transports;
  const chatLane = lanes?.find((lane) => lane.format === "openai");
  if (lanes && !chatLane) return { reason: "transports[] names no chat completions lane" };
  const format = chatLane ? "openai" : transport.format || "openai";
  if (!["openai", "claude"].includes(format)) return { reason: `wire format ${format}: no Rust executor serves it` };
  const blocking = BLOCKING_TRANSPORT.filter((key) => transport[key] !== undefined);
  if (blocking.length) return { reason: `transport ${blocking.join(", ")}: no Rust counterpart that serves it` };
  const chat = wireRequest(entry, chatLane);
  if (chat.reason || !lanes) return chat;
  // Rust picks the lane from the client's wire (ProviderConfig.claude_messages_url, responses_url): one set of static headers serves all lanes.
  for (const lane of lanes.filter((other) => other !== chatLane)) {
    if (!["claude", "openai-responses"].includes(lane.format)) return { reason: `transports[] ${lane.format} lane: no Rust lane serves it` };
    const other = wireRequest(entry, lane);
    if (other.reason) return other;
    if (JSON.stringify(sortedHeaders(other.headers)) !== JSON.stringify(sortedHeaders(chat.headers))) {
      return { reason: `${lane.format} lane sends other static headers than the chat lane` };
    }
    if (lane.format === "openai-responses" && (other.auth.header !== chat.auth.header || other.auth.scheme !== chat.auth.scheme)) {
      return { reason: "responses lane authenticates differently from the chat lane" };
    }
    chat[lane.format === "claude" ? "claude" : "responses"] = other;
  }
  return chat;
}

// A dedicated executor builds its own request; the row only carries the endpoint and the credential header.
function dedicatedTransport(entry) {
  const url = entry.transport.baseUrl;
  return { format: "openai", url, auth: { header: "Authorization", scheme: "bearer" }, authValue: `Bearer ${PROBE}`, headers: [], dedicated: true };
}

for (const entry of [...REGISTRY].sort((a, b) => (a.id < b.id ? -1 : 1))) {
  const { id } = entry;
  if (!/^[a-z0-9][a-z0-9.-]*$/.test(id)) throw new Error(`unexpected provider id ${id}`);
  if (rustIds.has(id)) {
    present.push(id);
    continue;
  }
  const out = (reason) => leftOut.push([id, reason]);
  if (REMOVED[id]) {
    out(REMOVED[id]);
    continue;
  }
  if (reserved.has(id)) collisions.push([id, "id", id, reserved.get(id)]);
  const dedicated = RUST_EXECUTOR.has(id);
  if (hasSpecializedExecutor(id) && !dedicated) {
    out(BROWSER_ONLY[id] ?? (reserved.has(id)
      ? `Busbar's dedicated executor serves it; the Rust ${reserved.get(id)} is the same service`
      : "Busbar serves it with a dedicated executor; Rust has none for this id"));
    continue;
  }
  if (!dedicated && (entry.noAuth || entry.transport?.noAuth)) {
    out("no-auth provider: Busbar sends 'Bearer undefined', Rust needs a default key");
    continue;
  }
  if (!CATEGORY[entry.category]) {
    out(`category ${entry.category} unknown to Rust`);
    continue;
  }
  let chat = null;
  if (entry.transport) {
    chat = dedicated ? dedicatedTransport(entry) : chatTransport(entry);
    if (chat.reason) {
      out(chat.reason);
      continue;
    }
  } else if (entry.systemoneConfig?.authHeader !== "bearer" || entry.systemoneConfig.authType !== "apikey") {
    out("media-only provider: its adapter lives in busbar-api, which this change does not touch");
    continue;
  }
  if (reserved.has(id)) {
    out(`id is already a Rust ${reserved.get(id)}`);
    continue;
  }
  generated.push({ entry, chat });
}

// ---- aliases ---------------------------------------------------------------------------------
const generatedIds = new Set(generated.map(({ entry }) => entry.id));
const claimed = new Map();
for (const item of generated) {
  const { entry } = item;
  const tokens = [...new Set([...(entry.aliases ?? []), entry.uiAlias, entry.alias].filter((token) => token && token !== entry.id))];
  item.tokens = [];
  for (const token of tokens) {
    const clash = rustIds.has(token) ? "Rust provider id"
      : reserved.has(token) ? `Rust ${reserved.get(token)}`
        : generatedIds.has(token) ? "generated provider id"
          : claimed.has(token) ? `generated alias of ${claimed.get(token)}`
            : null;
    if (clash) collisions.push([entry.id, "alias", token, clash]);
    else {
      claimed.set(token, entry.id);
      item.tokens.push(token);
    }
  }
  const published = entry.uiAlias || entry.alias || entry.id;
  item.published = published === entry.id || item.tokens.includes(published) ? published : entry.id;
}

// ---- Rust text -------------------------------------------------------------------------------
const lit = (text) => `"${[...text].map((ch) => {
  if (ch === "\\" || ch === '"') return `\\${ch}`;
  if (ch === "\n") return "\\n";
  if (ch === "\r") return "\\r";
  if (ch === "\t") return "\\t";
  return ch < " " || ch === "\u007f" ? `\\u{${ch.codePointAt(0).toString(16)}}` : ch;
}).join("")}"`;
const opt = (text) => (text === undefined || text === null ? null : `Some(${lit(text)})`);

function configRow({ entry, chat }) {
  const fields = [];
  const add = (name, value) => value !== null && fields.push(`            ${name}: ${value},`);
  const systemone = entry.systemoneConfig;
  add("base_url", chat && opt(chat.url));
  add("validate_url", opt(entry.transport?.validateUrl));
  add("auth_header", `Some("${chat ? chat.auth.header : "Authorization"}")`);
  add("auth_scheme", `Some(AuthScheme::${chat ? (chat.auth.scheme === "bearer" ? "Bearer" : "Raw") : "Bearer"})`);
  if (chat?.format === "claude") {
    add("format", "Some(ProviderFormat::Claude)");
    add("executor_kind", "ExecutorKind::Claude");
    add("claude_messages_url", opt(chat.url));
  }
  if (chat?.claude) {
    add("claude_messages_url", opt(chat.claude.url));
    if (chat.claude.auth.header !== chat.auth.header || chat.claude.auth.scheme !== chat.auth.scheme) {
      add("claude_auth_header", `Some(${lit(chat.claude.auth.header)})`);
      add("claude_auth_scheme", `Some(AuthScheme::${chat.claude.auth.scheme === "bearer" ? "Bearer" : "Raw"})`);
    }
  }
  add("responses_url", opt(chat?.responses?.url));
  add("no_auth", entry.noAuth || entry.transport?.noAuth ? "true" : null);
  if (chat?.headers.length) {
    add("static_headers", `&[\n${chat.headers.map(([name, value]) => `                (${lit(name)}, ${lit(value)}),`).join("\n")}\n            ]`);
  }
  // busbar-api's Sarvam lane (media/speech_vendors.rs) sends the multipart request Busbar's `transcribeSarvam` does.
  add("stt_url", entry.sttConfig?.format === "sarvam-stt" ? opt(entry.sttConfig.baseUrl) : null);
  add("systemone_url", opt(systemone?.baseUrl));
  add("systemone_path", opt(systemone?.path));
  add("hidden", entry.hidden ? "true" : null);
  add("stall_timeout_ms", entry.transport?.stallTimeoutMs ? String(entry.transport.stallTimeoutMs) : null);
  return `    (\n        ${lit(entry.id)},\n        ProviderConfig {\n${fields.join("\n")}\n            ..ProviderConfig::EMPTY\n        },\n    ),`;
}

const dropped = new Map(); // "field" -> provider ids, for what is left behind on purpose
const drop = (field, id) => dropped.set(field, [...(dropped.get(field) ?? []), id]);

function metaRow({ entry, published }) {
  const display = entry.display ?? {};
  const fields = [];
  const add = (name, value) => value !== null && value !== undefined && fields.push(`        ${name}: ${value},`);
  const kinds = [];
  for (const kind of entry.serviceKinds ?? ["llm"]) {
    if (SERVED_KINDS[kind]) kinds.push(`ServiceKind::${SERVED_KINDS[kind]}`);
    else drop(`serviceKinds[${kind}]`, entry.id);
  }
  if (entry.id === "sarvam") kinds.push("ServiceKind::Tts"); // our own lane, media/speech_vendors.rs
  const notice = display.notice;
  const fetcher = entry.modelsFetcher;
  add("id", lit(entry.id));
  add("name", lit(display.name ?? entry.id));
  add("alias", lit(published));
  add("category", `Category::${CATEGORY[entry.category]}`);
  add("auth_type", entry.authType && AUTH_TYPE[entry.authType] ? `Some(AuthType::${AUTH_TYPE[entry.authType]})` : null);
  add("color", opt(display.color));
  add("icon", opt(display.icon));
  add("priority", entry.priority ? String(entry.priority) : null);
  add("hidden", entry.hidden ? "true" : null);
  add("no_auth", entry.noAuth || entry.transport?.noAuth ? "true" : null);
  add("auth_modes", entry.authModes?.length ? `&[${entry.authModes.map((mode) => `AuthMode::${AUTH_MODE[mode]}`).join(", ")}]` : null);
  add("auth_hint", opt(entry.authHint));
  add("passthrough_models", entry.passthroughModels ? "true" : null);
  add("media_priority", display.mediaPriority || entry.mediaPriority ? String(display.mediaPriority || entry.mediaPriority) : null);
  add("service_kinds", kinds.length ? `&[${kinds.join(", ")}]` : null);
  add("website", opt(display.website));
  if (notice) {
    add("notice", `Some(Notice { text: ${opt(notice.text) ?? "None"}, api_key_url: ${opt(notice.apiKeyUrl) ?? "None"}, signup_url: ${opt(notice.signupUrl) ?? "None"} })`);
  }
  if (fetcher) {
    if (FETCHER[fetcher.type]) add("models_fetcher", `Some(Fetcher { url: ${lit(fetcher.url)}, kind: FetcherKind::${FETCHER[fetcher.type]} })`);
    else drop(`modelsFetcher.type=${fetcher.type}`, entry.id);
  }
  return `    ProviderMeta {\n${fields.join("\n")}\n        ..ProviderMeta::EMPTY\n    },`;
}

const models = [];
const modelKinds = [];
const modelFormats = [];
const upstreamIds = [];
const WIRE = { openai: "OpenAi", claude: "Claude", "openai-responses": "OpenAiResponses" };
for (const { entry } of generated) {
  const ids = [];
  const kinds = [];
  const formats = [];
  const upstream = [];
  for (const model of entry.models ?? []) {
    const id = typeof model === "string" ? model : model.id;
    if (model.targetFormat || model.supportedFormats) {
      const target = model.targetFormat ?? model.supportedFormats[0];
      const supported = model.supportedFormats ?? [target];
      if (![target, ...supported].every((wire) => WIRE[wire])) throw new Error(`${entry.id}/${id}: unknown wire format`);
      formats.push(`(${lit(id)}, WireFormat::${WIRE[target]}, &[${supported.map((wire) => `WireFormat::${WIRE[wire]}`).join(", ")}])`);
    }
    if (model.upstreamModelId && model.upstreamModelId !== id) upstream.push(`(${lit(id)}, ${lit(model.upstreamModelId)})`);
    const kind = typeof model === "string" ? "llm" : model.kind || model.type || "llm";
    if (!SERVED_KINDS[kind]) drop(`models[kind=${kind}]`, entry.id);
    else if (!ids.includes(id)) {
      ids.push(id);
      if (kind !== "llm") kinds.push([id, kind]);
    }
  }
  if (ids.length) models.push(`    (${lit(entry.id)}, &[${ids.map(lit).join(", ")}]),`);
  if (formats.length) modelFormats.push(`    (${lit(entry.id)}, &[${formats.join(", ")}]),`);
  if (upstream.length) upstreamIds.push(`    (${lit(entry.id)}, &[${upstream.join(", ")}]),`);
  if (kinds.length) modelKinds.push(`    (${lit(entry.id)}, &[${kinds.map(([id, kind]) => `(${lit(id)}, ${lit(kind)})`).join(", ")}]),`);
}

// Hand-written Rust rows whose model ids Busbar renames on the way out.
for (const entry of REGISTRY.filter(({ id }) => ["blackbox", "deepseek", "xiaomi-mimo"].includes(id))) {
  const renamed = entry.models.filter((model) => model.upstreamModelId && model.upstreamModelId !== model.id);
  upstreamIds.push(`    (${lit(entry.id)}, &[${renamed.map((model) => `(${lit(model.id)}, ${lit(model.upstreamModelId)})`).join(", ")}]),`);
}

const providerRows = generated.map(configRow);
const metaRows = generated.map(metaRow);
const aliasRows = generated.flatMap((item) => item.tokens.map((token) => [token, item.entry.id]))
  .sort(([a], [b]) => (a < b ? -1 : 1)).map(([token, id]) => `    (${lit(token)}, ${lit(id)}),`);
const registryAliasRows = generated.filter((item) => item.published !== item.entry.id)
  .map((item) => `    (${lit(item.entry.id)}, ${lit(item.published)}),`);

const body = [
  `type Pairs = &'static [(&'static str, &'static str)];\ntype ModelFormats = &'static [(&'static str, WireFormat, &'static [WireFormat])];`,
  `#[rustfmt::skip]\npub(super) static PROVIDERS: &[(&str, ProviderConfig)] = &[\n${providerRows.join("\n")}\n];`,
  `#[rustfmt::skip]\npub(super) static META: &[ProviderMeta] = &[\n${metaRows.join("\n")}\n];`,
  `// alias -> provider id\npub(super) static ALIASES: &[(&str, &str)] = &[\n${aliasRows.join("\n")}\n];`,
  `// provider id -> published model prefix\npub(super) static REGISTRY_ALIASES: &[(&str, &str)] = &[\n${registryAliasRows.join("\n")}\n];`,
  `// provider id -> static model ids\npub(crate) static MODELS: &[(&str, &[&str])] = &[\n${models.join("\n")}\n];`,
  `// provider id -> (model id, kind) for the models that are not chat models\npub(crate) static MODEL_KINDS: &[(&str, Pairs)] = &[\n${modelKinds.join("\n")}\n];`,
  `// provider id -> (model id, target wire, wires the model accepts) where Busbar declares them\npub(crate) static MODEL_FORMATS: &[(&str, ModelFormats)] = &[\n${modelFormats.join("\n")}\n];`,
  `// provider id -> (model id, id the upstream expects) where the two differ\npub(crate) static UPSTREAM_IDS: &[(&str, Pairs)] = &[\n${upstreamIds.join("\n")}\n];`,
].join("\n\n");
const imports = (names, from) => {
  const used = names.filter((name) => new RegExp(`\\b${name}\\b`).test(body));
  return used.length ? `use super::${from}::{${used.join(", ")}};\n` : "";
};
const rustText = `// Written by scripts/busbar_providers.mjs from Busbar's committed registry. Do not edit; rerun the script.\n\n${
  /\bWireFormat\b/.test(body) ? "use crate::models::WireFormat;\n" : ""}${
  imports(["AuthScheme", "ExecutorKind", "ProviderConfig", "ProviderFormat"], "config")}${
  imports(["AuthMode", "AuthType", "Category", "Fetcher", "FetcherKind", "Notice", "ProviderMeta", "ServiceKind"], "meta")}\n${body}\n`;

// ---- golden fixture --------------------------------------------------------------------------
const golden = generated.map(({ entry, chat }) => ({
  id: entry.id,
  url: chat ? chat.url : null,
  authHeader: chat ? chat.auth.header : "Authorization",
  authValue: chat ? chat.authValue : `Bearer ${PROBE}`,
  headers: chat ? chat.headers : [],
  dedicated: chat?.dedicated ?? false,
  claude: chat?.claude ? { url: chat.claude.url, authHeader: chat.claude.auth.header, authValue: chat.claude.authValue } : null,
  responses: chat?.responses ? { url: chat.responses.url, authHeader: chat.responses.auth.header, authValue: chat.responses.authValue } : null,
  systemone: entry.systemoneConfig ? { url: entry.systemoneConfig.baseUrl, path: entry.systemoneConfig.path ?? null } : null,
}));

writeFileSync(join(crate, "src/registry/busbar_data.rs"), rustText);
mkdirSync(join(crate, "tests/fixtures"), { recursive: true });
writeFileSync(join(crate, "tests/fixtures/busbar_provider_golden.json"), `${JSON.stringify({ probeKey: PROBE, providers: golden }, null, 2)}\n`);

// ---- report ----------------------------------------------------------------------------------
const MAPPED = new Set(["id", "alias", "aliases[]", "uiAlias", "category", "authType", "authModes[]", "display.name", "display.icon",
  "display.color", "display.website", "display.notice.text", "display.notice.apiKeyUrl", "display.notice.signupUrl", "display.mediaPriority",
  "transport.baseUrl", "transport.validateUrl", "transport.format", "transport.urlSuffix", "transport.stallTimeoutMs", "models[].id",
  "models[].kind", "models[].type", "systemoneConfig.baseUrl", "sttConfig.baseUrl", "sttConfig.format", "sttConfig.authType", "sttConfig.authHeader", "systemoneConfig.path", "systemoneConfig.authHeader", "modelsFetcher.url",
  "modelsFetcher.type", "passthroughModels", "noAuth", "transport.noAuth", "models[].targetFormat", "models[].supportedFormats[]", "models[].upstreamModelId",
  "transports[].format", "transports[].baseUrl", "transports[].auth.combined", "transports[].auth.header", "transports[].auth.scheme", "transports[].auth.anthropicVersion", "priority", "hidden", "mediaPriority", "authHint", "serviceKinds[]"]);
const isMapped = (path) => MAPPED.has(path) || /^transports?(\[\])?\.(headers|auth)\./.test(path);
const leaves = (value, prefix, found) => {
  if (Array.isArray(value)) value.forEach((item) => (item && typeof item === "object" ? leaves(item, `${prefix}[]`, found) : found.add(`${prefix}[]`)));
  else if (value && typeof value === "object") Object.entries(value).forEach(([key, item]) => leaves(item, prefix ? `${prefix}.${key}` : key, found));
  else found.add(prefix);
};
const unmapped = new Map();
for (const { entry } of generated) {
  const found = new Set();
  leaves(entry, "", found);
  for (const path of found) if (!isMapped(path)) unmapped.set(path, [...(unmapped.get(path) ?? []), entry.id]);
}
for (const [field, ids] of dropped) unmapped.set(field, ids);
const capsRows = generated.filter(({ entry }) => PROVIDER_CAPABILITIES[entry.id] || PROVIDER_CAPABILITIES[entry.alias]).map(({ entry }) => entry.id);
const pricingRows = generated.filter(({ entry }) => PROVIDER_PRICING[entry.id] || PROVIDER_PRICING[entry.alias]).map(({ entry }) => entry.id);

const lines = [`Busbar registry entries: ${REGISTRY.length}; already in Rust: ${present.length}; generated: ${generated.length}; left out: ${leftOut.length}`, "", "## Left out"];
for (const [id, reason] of leftOut) lines.push(`${id}: ${reason}`);
lines.push("", "## Collisions (the Rust side is kept)");
for (const [id, kind, token, clash] of collisions) lines.push(`${id}: ${kind} ${token} is a ${clash}`);
lines.push("", "## Busbar fields with no Rust counterpart");
for (const [path, ids] of [...unmapped].sort(([a], [b]) => (a < b ? -1 : 1))) {
  lines.push(`${path}: ${ids.length === generated.length ? "all generated providers" : `${ids.length}: ${ids.join(", ")}`}`);
}
lines.push("", `PROVIDER_CAPABILITIES rows for generated providers (not ported): ${capsRows.join(", ") || "none"}`);
lines.push(`PROVIDER_PRICING rows for generated providers (not ported): ${pricingRows.join(", ") || "none"}`);
console.log(lines.join("\n"));
process.exit(0);
