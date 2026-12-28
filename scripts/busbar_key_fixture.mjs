// Writes crates/busbar-server/tests/fixtures/busbar_keys.sql: the key, usage, connection, combo and
// settings tables as Busbar itself writes them.
//   node scripts/busbar_key_fixture.mjs [busbar checkout]
// Busbar's committed sources are copied out first, so the checkout and ~/.busbar stay untouched.
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";

const root = resolve(import.meta.dirname, "..");
const checkout = resolve(process.argv[2] || join(homedir(), "Desktop/Source-Codes/busbar"));
mkdirSync(join(root, ".tmp"), { recursive: true });
const work = mkdtempSync(join(root, ".tmp/busbar-fixture-"));
process.on("exit", () => rmSync(work, { recursive: true, force: true }));
execFileSync("sh", ["-c", 'git -C "$1" archive HEAD package.json src open-sse | tar -x -C "$2"', "sh", checkout, work]);
symlinkSync(join(checkout, "node_modules"), join(work, "node_modules"));
process.env.DATA_DIR = join(work, "data");
process.env.HOME = work;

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
const { createApiKey } = await load("src/lib/db/repos/apiKeysRepo.js");
const { saveRequestUsage } = await load("src/lib/db/repos/usageRepo.js");
const { createProviderConnection } = await load("src/lib/db/repos/connectionsRepo.js");
const { createCombo } = await load("src/lib/db/repos/combosRepo.js");
const { setModelAlias } = await load("src/lib/db/repos/aliasRepo.js");
const { disableModels } = await load("src/lib/db/repos/disabledModelsRepo.js");
const keys = [
  ["plain"],
  ["endpoints", ["chat"]],
  ["models", [], { access: { restricted: true, allow: ["deepseek/deepseek-chat"] } }],
  ["client", [], { clientEmail: "Client@Example.com" }],
  ["rpm", [], { limits: { maxRequestsPerMinute: 2 } }],
  ["budget-spent", [], { limits: { maxBudgetUsd: 1, budgetResetPeriod: "total" } }],
  ["budget-left", [], { limits: { maxBudgetUsd: 1000, budgetResetPeriod: "total" } }],
  ["budget-zero", [], { limits: { maxBudgetUsd: 0 } }],
  ["access-mix", [], { access: { restricted: true, allow: ["mix"] } }],
  ["access-case", [], { access: { restricted: true, allow: ["gpt-4o"] } }],
  ["access-empty", [], { access: { restricted: true, allow: [] } }],
  ["client-off", [], { clientEmail: "off@example.com" }],
  ["client-other", [], { clientEmail: "other@example.com" }],
  ["client-listed", [], { clientEmail: "listed@example.com", access: { restricted: true, allow: ["deepseek/deepseek-chat"] } }],
];
const created = {};
for (const [name, endpoints, options] of keys) {
  const apiKey = await createApiKey(name, "machine-1", endpoints, options);
  created[name] = apiKey;
  const { key } = apiKey;
  if (!/^budget-(spent|left)$/.test(name)) continue;
  await saveRequestUsage({
    provider: "deepseek", model: "deepseek-chat", connectionId: "conn-deepseek", apiKey: key,
    endpoint: "/v1/chat/completions", status: "ok",
    tokens: { prompt_tokens: 50_000_000, completion_tokens: 50_000_000 },
  });
}

// Connections: the operator's, and one per client account, written the way Busbar's dashboard
// writes a client's own provider (inactive for the operator, switched on by `clientActive`).
// The tests point every `baseUrl` at a fake upstream.
const placeholder = "http://127.0.0.1:9/chat/completions";
const connect = (name, provider, owner, clientActive = true) => createProviderConnection({
  provider, authType: "apikey", name, apiKey: `sk-${name}`,
  isActive: owner ? false : true,
  providerSpecificData: owner
    ? { baseUrl: placeholder, ownerKeyId: created[owner].id, ownerEmail: created[owner].clientEmail, clientActive }
    : { baseUrl: placeholder },
});
await connect("op-deepseek", "deepseek");
await connect("op-openai", "openai");
await connect("client-deepseek", "deepseek", "client");
await connect("client-off-deepseek", "deepseek", "client-off", false);
await connect("client-listed-deepseek", "deepseek", "client-listed");
await connect("other-deepseek", "deepseek", "client-other");
await createCombo({ name: "Mix", models: ["deepseek/deepseek-chat", "deepseek/deepseek-reasoner"] });
await createCombo({ name: "gpt-4o", models: ["deepseek/deepseek-chat"] });
await setModelAlias("fast", "deepseek/deepseek-chat");
await setModelAlias("slow", "deepseek/deepseek-reasoner");
await disableModels("deepseek", ["deepseek-reasoner"], created.client.id);

const db = new DatabaseSync(join(process.env.DATA_DIR, "db/data.sqlite"), { readOnly: true });
const literal = (value) => (typeof value === "string" ? `'${value.replaceAll("'", "''")}'` : String(value));
const lines = ["-- Written by scripts/busbar_key_fixture.mjs with Busbar's own code. Do not edit."];
for (const table of ["apiKeys", "usageHistory", "providerConnections", "combos", "kv"]) {
  lines.push(`${db.prepare("SELECT sql FROM sqlite_master WHERE name = ?").get(table).sql};`);
  for (const row of db.prepare(`SELECT * FROM ${table}`).all()) {
    lines.push(`INSERT INTO ${table}(${Object.keys(row).join(",")}) VALUES(${Object.values(row).map(literal).join(",")});`);
  }
}
const out = join(root, "crates/busbar-server/tests/fixtures/busbar_keys.sql");
mkdirSync(join(out, ".."), { recursive: true });
writeFileSync(out, `${lines.join("\n")}\n`);
console.log(out);
process.exit(0);
