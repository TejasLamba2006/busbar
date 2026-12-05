/**
 * Perch (app.perchai.app / npm perchai-cli): plan-based coding-agent model proxy.
 * Auth: Supabase PKCE browser login (Google/GitHub) → Supabase access+refresh JWT.
 * Chat: POST /api/perch-terminal/turn-ticket (40-call ticket) then POST /api/perch-terminal/model-call
 * with a wrapper body; the stream is custom `data: {type:...}` events, re-emitted as OpenAI SSE by the executor.
 * Model ids are the CLI picker keys; `upstreamModelId` is the server option id sent as manualModelOptionId.
 */
export default {
  id: "perch",
  priority: 187,
  alias: "perch",
  aliases: ["pc"],
  uiAlias: "pc",
  display: {
    name: "Perch (Plan-Based)",
    icon: "terminal",
    color: "#0EA5E9",
    textIcon: "PC",
    website: "https://perchai.app",
    notice: {
      text: "Sign in with Google or GitHub in the browser popup. Busbar keeps its own Perch session; do not paste the perchai-cli session file (Supabase rotates refresh tokens, so sharing one logs the other out). Available models depend on your Perch plan.",
    },
    deprecated: true,
    deprecationNotice:
      "Warning: Perch's endpoints are not a public API and its terms say Perch credits cannot be spent through third-party clients. Routing it through Busbar may lead to rate limits or account suspension. Use at your own risk, ideally with a secondary account.",
  },
  category: "oauth",
  authModes: ["oauth"],
  hasOAuth: true,
  transport: {
    baseUrl: "https://app.perchai.app/api/perch-terminal/model-call",
    format: "openai",
  },
  models: [
    // Starter
    { id: "deepseek-flash-starter", name: "DeepSeek V4.1 Flash 1017 (Starter)", upstreamModelId: "openrouter-deepseek-deepseek-v4-1-flash-crusoe" },
    { id: "ernie-5.5-flash-starter", name: "ERNIE 5.5 Flash (Starter)", upstreamModelId: "qianfan-ernie-5-5-flash-preview" },
    { id: "glm-5.3-flash-starter", name: "GLM 5.3 Flash (Starter)", upstreamModelId: "openrouter-z-ai-glm-5-3-flash-crusoe" },
    { id: "hy4-flash-starter", name: "Hunyuan hy4 Flash (Starter, Free)", upstreamModelId: "opencode-hy4-flash-free" },
    { id: "beam-1.0-starter", name: "Beam 1.0 (Starter)", upstreamModelId: "openrouter-reflection-beam-1-0-501b-a23b" },
    { id: "deepseek-v4.1-flash-promo", name: "DeepSeek V4.1 Flash (Promo)", upstreamModelId: "promo-deepseek-v4-1-flash-1017" },
    // Reusable promo slot: Perch's server maps it to whichever free promo is live (e.g. Qwen4 Free).
    // ponytail: label is server-configured (promo_model_v1), so the name here is generic.
    { id: "promo-model", name: "Perch Promo Model (current free promo, e.g. Qwen4)", upstreamModelId: "promo-model" },
    // Pro
    { id: "claude-opus-5.5", name: "Claude Opus 5.5", upstreamModelId: "anthropic-claude-opus-5-5" },
    { id: "claude-sonnet-5.5", name: "Claude Sonnet 5.5", upstreamModelId: "anthropic-claude-sonnet-5-5" },
    { id: "claude-haiku-5.5", name: "Claude Haiku 5.5", upstreamModelId: "anthropic-claude-haiku-5-5" },
    { id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", upstreamModelId: "gemini-gemini-4-hydrogen" },
    { id: "gemini-4-carbon", name: "Gemini 4 Carbon", upstreamModelId: "gemini-gemini-4-carbon" },
    { id: "gemini-4-argon", name: "Gemini 4 Argon", upstreamModelId: "gemini-gemini-4-argon" },
    { id: "gpt-6.2-sol", name: "GPT-6.2 Sol", upstreamModelId: "azure-foundry-gpt-6-2-sol" },
    { id: "gpt-6.1-sol", name: "GPT-6.1 Sol", upstreamModelId: "azure-foundry-gpt-6-1-sol" },
    { id: "gpt-6.1-terra", name: "GPT-6.1 Terra", upstreamModelId: "azure-foundry-gpt-6-1-terra" },
    { id: "gpt-6-luna", name: "GPT-6 Luna", upstreamModelId: "azure-foundry-gpt-6-luna" },
    { id: "kimi-3.1-pro", name: "Kimi K3.1 Pro", upstreamModelId: "openrouter-moonshotai-kimi-k3-1-pro" },
    { id: "kimi-3", name: "Kimi K3", upstreamModelId: "azure-foundry-fw-kimi-k3" },
    { id: "grok-4.7", name: "Grok 4.7", upstreamModelId: "azure-foundry-grok-4-7" },
    { id: "grok-4.6", name: "Grok 4.6", upstreamModelId: "bedrock-mantle-xai-grok-4-6" },
    { id: "glm-5.4", name: "GLM 5.4", upstreamModelId: "openrouter-z-ai-glm-5-4-crusoe" },
    { id: "glm-5.3", name: "GLM 5.3", upstreamModelId: "openrouter-z-ai-glm-5-3-crusoe" },
    { id: "glm-5.3-flash", name: "GLM 5.3 Flash", upstreamModelId: "openrouter-z-ai-glm-5-3-flash-crusoe-pro" },
    { id: "deepseek-v4.1-flash-1017", name: "DeepSeek V4.1 Flash (1017)", upstreamModelId: "openrouter-deepseek-deepseek-v4-1-flash-crusoe-pro" },
    { id: "qwen-3.8-flash", name: "Qwen 3.8 Flash", upstreamModelId: "openrouter-qwen-qwen3-8-flash" },
    { id: "qwen-3.8-max", name: "Qwen 3.8 Max", upstreamModelId: "openrouter-qwen-qwen3-8-max-0902" },
    { id: "hy4", name: "Hunyuan hy4", upstreamModelId: "openrouter-tencent-hy4" },
    { id: "ergo-1.0", name: "Ergo 1.0", upstreamModelId: "openrouter-amazon-ergo-1-0" },
    // Ultra
    { id: "claude-fable-5.2", name: "Claude Fable 5.2", upstreamModelId: "anthropic-claude-fable-5-2" },
    { id: "claude-fable-5.1", name: "Claude Fable 5.1", upstreamModelId: "openrouter-anthropic-claude-fable-5-1" },
    { id: "gemini-4-neon", name: "Gemini 4 Neon", upstreamModelId: "gemini-gemini-4-neon" },
    { id: "gpt-6.2-astra", name: "GPT-6.2 Astra", upstreamModelId: "azure-foundry-gpt-6-2-astra" },
    { id: "gpt-6-astra", name: "GPT-6 Astra", upstreamModelId: "azure-foundry-gpt-6-astra" },
    // Server-side automatic routing (Roost)
    { id: "auto", name: "Perch Auto (Roost)" },
  ],
  oauth: {
    appUrl: "https://app.perchai.app",
    configUrl: "https://app.perchai.app/api/perch-terminal/cli-auth/config",
    cliVersion: "2.4.147",
  },
};
