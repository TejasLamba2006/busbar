// Sarvam STT transport: dispatch on sttConfig.format "sarvam-stt", api-subscription-key
// auth, multipart file/model/language_code, `transcript` → OpenAI {text}.
import { describe, it, expect, vi, afterEach } from "vitest";

import { handleSttCore } from "open-sse/handlers/sttCore.js";
import { PROVIDER_MODELS } from "open-sse/config/providerModels.js";
import { AI_PROVIDERS } from "@/shared/constants/providers";

const CFG = AI_PROVIDERS.sarvam.sttConfig;

function mkFormData(extra = {}) {
  const fd = new FormData();
  fd.set("file", new File([new Uint8Array([1, 2, 3, 4])], "a.wav", { type: "audio/wav" }));
  for (const [k, v] of Object.entries(extra)) fd.set(k, v);
  return fd;
}

function stubFetch(status = 200, body = { request_id: "r1", transcript: "नमस्ते", language_code: "hi-IN" }) {
  const calls = [];
  vi.stubGlobal("fetch", async (url, opts) => {
    calls.push({ url: String(url), opts });
    return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
  });
  return calls;
}

const run = (formData) => handleSttCore({
  provider: "sarvam", model: "saarika:v2.5", formData, credentials: { apiKey: "sv-TEST" }, sttConfig: CFG,
});

describe("Sarvam STT", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("registers saarika:v2.5 for STT and keeps the chat models", () => {
    const models = PROVIDER_MODELS.sarvam;
    expect(models.find((m) => m.id === "saarika:v2.5")?.kind).toBe("stt");
    expect(models.map((m) => m.id)).toEqual(expect.arrayContaining(["sarvam-105b", "sarvam-30b"]));
    expect(AI_PROVIDERS.sarvam.serviceKinds).toEqual(expect.arrayContaining(["llm", "stt"]));
  });

  it("sends file, model and language_code with the subscription-key header", async () => {
    const calls = stubFetch();
    const result = await run(mkFormData({ language: "hi-IN" }));
    expect(calls[0].url).toBe("https://api.sarvam.ai/speech-to-text");
    expect(calls[0].opts.headers).toEqual({ "api-subscription-key": "sv-TEST" });
    const form = calls[0].opts.body;
    expect(form.get("model")).toBe("saarika:v2.5");
    expect(form.get("language_code")).toBe("hi-IN");
    expect(form.get("file")).toBeTruthy();
    expect(await result.response.json()).toEqual({ text: "नमस्ते", language: "hi-IN" });
  });

  it("omits a blank language so Sarvam auto-detects", async () => {
    const calls = stubFetch();
    await run(mkFormData({ language: " " }));
    expect(calls[0].opts.body.has("language_code")).toBe(false);
  });

  it("returns the upstream error status and message", async () => {
    stubFetch(403, { error: { message: "Invalid API key" } });
    const result = await run(mkFormData());
    expect(result.success).toBe(false);
    expect(result.status).toBe(403);
    expect(result.error).toContain("Invalid API key");
  });
});
