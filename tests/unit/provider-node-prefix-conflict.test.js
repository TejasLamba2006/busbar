import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, it, expect, beforeAll, afterAll } from "vitest";

const previousDataDir = process.env.DATA_DIR;
const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "prefix-"));
let db;
let create;
let update;

const body = (data) => new Request("http://localhost/api/provider-nodes", { method: "POST", body: JSON.stringify(data) });
const node = (prefix, name = "Mine") => ({ name, prefix, apiType: "chat", baseUrl: "https://example.invalid/v1" });
const put = (id, data) => update(body(data), { params: Promise.resolve({ id }) });

beforeAll(async () => {
  process.env.DATA_DIR = dataDir;
  db = await import("@/lib/db/index.js");
  ({ POST: create } = await import("@/app/api/provider-nodes/route.js"));
  ({ PUT: update } = await import("@/app/api/provider-nodes/[id]/route.js"));
});

afterAll(() => {
  if (previousDataDir === undefined) delete process.env.DATA_DIR;
  else process.env.DATA_DIR = previousDataDir;
  fs.rmSync(dataDir, { recursive: true, force: true });
});

describe("custom provider prefix conflicts", () => {
  it("refuses a built-in alias or id with the clash named", async () => {
    const res = await create(body(node("fp")));
    expect(res.status).toBe(409);
    expect(await res.json()).toEqual({
      error: 'Prefix "fp" is already used by provider alias "fp". Choose a different prefix.',
      code: "PREFIX_CONFLICT",
      prefix: "fp",
      conflict: 'provider alias "fp"',
    });
    const byId = await create(body(node("  FreePi ")));
    expect(byId.status).toBe(409);
    expect((await byId.json()).conflict).toBe('provider "freepi"');
  });

  it("accepts a free prefix once, and refuses a second node with it", async () => {
    expect((await create(body(node("acme", "Acme")))).status).toBe(201);
    const dup = await create(body(node("ACME")));
    expect(dup.status).toBe(409);
    expect((await dup.json()).conflict).toBe('provider node "Acme"');
  });

  it("lets an already clashing node be edited while its prefix stays", async () => {
    await db.createProviderNode({ id: "openai-compatible-chat-old", type: "openai-compatible", ...node("fp", "Old") });
    const res = await put("openai-compatible-chat-old", node("fp", "Renamed"));
    expect(res.status).toBe(200);
    expect((await res.json()).node.name).toBe("Renamed");
    expect((await put("openai-compatible-chat-old", node("free-pi"))).status).toBe(409);
  });
});
