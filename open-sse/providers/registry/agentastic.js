/**
 * Agentastic — coding-agent subscription (api.agentastic.ai).
 *
 * Wire protocol: OpenAI Responses API (`/v1/responses`) with the CLI identity
 * headers (`originator: agentastic-tui`, `session-id`, `thread-id`,
 * `x-client-request-id`, `x-codex-window-id`, `x-codex-turn-metadata`).
 * Free-tier ("free coding") models reject requests that lack a conversation /
 * turn identifier, so the executor always populates those headers.
 *
 * Auth: OAuth (PKCE S256) against agentastic.com/signup → api.agentastic.ai
 * `/v1/auth/provider/exchange`; tokens are Supabase JWTs refreshed at
 * auth.agentastic.ai/auth/v1/token?grant_type=refresh_token.
 *
 * Reverse engineered from the Agentastic 0.28.1 standalone binary.
 */

// Public (anon) Supabase key embedded in the Agentastic client.
const AGENTASTIC_SUPABASE_ANON_KEY =
  "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6ImFkYWlqdmV3cm5sbGJ2dWlsYXZnIiwicm9sZSI6ImFub24iLCJpYXQiOjE3NDcwMTkyMDIsImV4cCI6MjA2MjU5NTIwMn0.UZiNOfW1I8D5AIqdp6GXyouxHdVKRsehc38vr4J2ZrU";

export default {
  id: "agentastic",
  priority: 60,
  alias: "ast",
  aliases: ["agentastic-ai"],
  uiAlias: "ast",
  hasFree: true,
  display: {
    name: "Agentastic",
    icon: "smart_toy",
    color: "#7C3AED",
    textIcon: "AS",
    website: "https://www.agentastic.com",
    notice: {
      signupUrl: "https://www.agentastic.com/signup",
      text: "Sign in with your Agentastic account (free tier includes Particle 1, Agentastic Free/Fast, Gemini Flash-Lite, GPT-6 Luna, Mistral Flash and more).",
    },
  },
  category: "oauth",
  authType: "oauth",
  authModes: ["oauth"],
  hasOAuth: true,
  thinkingConfig: {
    options: ["none", "low", "medium", "high", "xhigh", "max"],
    defaultMode: "medium",
  },
  transport: {
    baseUrl: "https://api.agentastic.ai/v1/responses",
    format: "openai-responses",
    forceStream: true,
    modelsUrl: "https://api.agentastic.ai/v1/models",
    validateUrl: "https://api.agentastic.ai/v1/models",
    userUrl: "https://api.agentastic.ai/v1/user/profile",
    headers: {
      originator: "agentastic-tui",
      "User-Agent": "agentastic-tui/0.28.1",
    },
    retry: {
      429: { attempts: 2, delayMs: 2000 },
      502: { attempts: 2, delayMs: 1500 },
      503: { attempts: 2, delayMs: 1500 },
    },
  },
  // Chat / agent models from GET https://api.agentastic.ai/v1/models.
  // Accessibility is plan-gated server-side (the catalog marks the free-tier
  // rows); image + embedding models are omitted here.
  models: [
    { id: "agentastic:free", name: "Agentastic Free", contextLength: 1048576, maxOutputTokens: 16384 },
    { id: "agentastic:agent", name: "Agentastic", contextLength: 1050000, maxOutputTokens: 128000 },
    { id: "agentastic:fast", name: "Agentastic Fast", contextLength: 1048576, maxOutputTokens: 128000 },
    { id: "agentastic:qwen", name: "Qwen3.8 2.4T A95B", contextLength: 1048576, maxOutputTokens: 131072 },
    { id: "agentastic:qwen-max", name: "Qwen4 Max", contextLength: 1000000, maxOutputTokens: 393216 },
    { id: "agentastic:qwen-plus", name: "Qwen3.7 Plus", contextLength: 1000000, maxOutputTokens: 131072 },
    { id: "agentastic:qwen-dense", name: "Qwen3.8 27B", contextLength: 1000000, maxOutputTokens: 131072 },
    { id: "agentastic:qwen-flash", name: "Qwen 3.8 Flash", contextLength: 1000000, maxOutputTokens: 131072 },
    { id: "agentastic:fable", name: "Claude Fable 5.2", contextLength: 1000000, maxOutputTokens: 128000 },
    { id: "agentastic:opus", name: "Claude Opus 5.6", contextLength: 1000000, maxOutputTokens: 128000 },
    { id: "agentastic:sonnet", name: "Claude Sonnet 5.6", contextLength: 1000000, maxOutputTokens: 128000 },
    { id: "agentastic:haiku", name: "Claude Haiku 5.5", contextLength: 1000000, maxOutputTokens: 128000 },
    { id: "agentastic:deepseek", name: "Deepseek v4 Pro (latest)", contextLength: 1048576, maxOutputTokens: 384000 },
    { id: "agentastic:deepseek-flash", name: "DeepSeek V4.1 Flash (latest)", contextLength: 1048576, maxOutputTokens: 131072 },
    { id: "agentastic:deepseek-fast", name: "DeepSeek V4.1 Flash Fast", contextLength: 1048576, maxOutputTokens: 131072 },
    { id: "agentastic:flash", name: "Google Gemini 3.8 Flash", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:flash-lite", name: "Google Gemini 3.5 Flash-Lite", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:gemini", name: "Google Gemini 4 Neon", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:carbon", name: "Google Gemini 4 Carbon", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:helium", name: "Google Gemini Helium", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:hydrogen", name: "Google Gemini 4 Hydrogen", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:gemma", name: "Google Gemma 4 31B", contextLength: 262144, maxOutputTokens: 16384 },
    { id: "agentastic:glm", name: "Z.ai GLM-5.4", contextLength: 1048576, maxOutputTokens: 131072 },
    { id: "agentastic:glm-flash", name: "Z.ai GLM Flash (latest)", contextLength: 1048576, maxOutputTokens: 131072 },
    { id: "agentastic:muse-wonder", name: "Meta Muse Wonder", contextLength: 1048576, maxOutputTokens: 943718 },
    { id: "agentastic:muse-spark", name: "Meta Muse Spark 1.3", contextLength: 1048576, maxOutputTokens: 943718 },
    { id: "agentastic:muse-spark-contributer", name: "Meta Muse Spark 1.3 (Contributor)", contextLength: 1000000, maxOutputTokens: 943718 },
    { id: "agentastic:muse-ember", name: "Meta Muse Ember", contextLength: 1048576, maxOutputTokens: 524288 },
    { id: "agentastic:muse-glimmer", name: "Meta Muse Glimmer 1.5", contextLength: 1048576, maxOutputTokens: 943718 },
    { id: "agentastic:gpt-astra", name: "OpenAI GPT-6.3 Astra", contextLength: 1050000, maxOutputTokens: 128000 },
    { id: "agentastic:gpt", name: "OpenAI GPT-6.2 Sol", contextLength: 1050000, maxOutputTokens: 128000 },
    { id: "agentastic:gpt-terra", name: "OpenAI GPT-6.1 Terra", contextLength: 1050000, maxOutputTokens: 128000 },
    { id: "agentastic:gpt-luna", name: "OpenAI GPT-6 Luna", contextLength: 1050000, maxOutputTokens: 128000 },
    { id: "agentastic:grok", name: "xAI Grok 4.7", contextLength: 500000, maxOutputTokens: 450000 },
    { id: "agentastic:ernie", name: "Baidu ERNIE 5.5 Flash Preview", contextLength: 1024000, maxOutputTokens: 921600 },
    { id: "agentastic:seed-flash", name: "ByteDance Seed 2.0 Mini", contextLength: 262144, maxOutputTokens: 32768 },
    { id: "agentastic:seed-2-lite", name: "ByteDance Seed 2.1 Turbo", contextLength: 262144, maxOutputTokens: 235929 },
    { id: "agentastic:nemo", name: "Mistral Ministral 3 8B", contextLength: 262144, maxOutputTokens: 209715 },
    { id: "agentastic:mistral-small", name: "Mistral Small 4", contextLength: 262144, maxOutputTokens: 209715 },
    { id: "agentastic:mistral-medium", name: "Mistral Medium 3.5", contextLength: 262144, maxOutputTokens: 209715 },
    { id: "agentastic:nemotron-super", name: "NVIDIA Nemotron 3.5 Super VL", contextLength: 1048576, maxOutputTokens: 943718 },
    { id: "agentastic:mistral", name: "Mistral Large 4", contextLength: 1048576, maxOutputTokens: 262144 },
    { id: "agentastic:mistral-flash", name: "Mistral 5 Flash", contextLength: 1048576, maxOutputTokens: 262144 },
    { id: "agentastic:minimax", name: "MiniMax M4", contextLength: 1000000, maxOutputTokens: 524288 },
    { id: "agentastic:minimax-3.1", name: "MiniMax M3.1 Flash", contextLength: 1048576, maxOutputTokens: 524288 },
    { id: "agentastic:ampersand", name: "Ampersand (Humans&)", contextLength: 1000000, maxOutputTokens: 32768 },
    { id: "agentastic:sonar", name: "Perplexity Sonar", contextLength: 127072, maxOutputTokens: 114364 },
    { id: "agentastic:sonar-pro", name: "Perplexity Sonar Pro", contextLength: 200000, maxOutputTokens: 8000 },
    { id: "agentastic:xiaomi/mimo-v2.6-pro", name: "Xiaomi MiMo V2.6 Pro", contextLength: 1048576, maxOutputTokens: 131072 },
    { id: "agentastic:hy", name: "Tencent Hy4", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:hy-flash", name: "Tencent Hy4 Flash", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:particle", name: "Particle 1 (free)", contextLength: 1048576, maxOutputTokens: 128000 },
    { id: "agentastic:fugu-ultra", name: "Fugu Ultra", contextLength: 1000000, maxOutputTokens: 128000 },
    { id: "agentastic:fugu-max", name: "Fugu Max v2", contextLength: 1000000, maxOutputTokens: 128000 },
    { id: "agentastic:ergo", name: "Amazon Ergo", contextLength: 1048568, maxOutputTokens: 131072 },
    { id: "agentastic:step", name: "StepFun Step 5", contextLength: 1000000, maxOutputTokens: 64000 },
    { id: "agentastic:inkling-2-mini", name: "Thinking Machines Inkling 2 Mini", contextLength: 1048576, maxOutputTokens: 65536 },
    { id: "agentastic:xiaomi/mimo-v2.6-flash-mopd", name: "Xiaomi MiMo V2.6 Flash MOPD", contextLength: 1048576, maxOutputTokens: 32768 },
    { id: "agentastic:kimi", name: "MoonshotAI Kimi K3.1 Pro", contextLength: 1048576, maxOutputTokens: 943718 },
  ],
  oauth: {
    authorizeUrl: "https://agentastic.com/signup",
    tokenUrl: "https://api.agentastic.ai/v1/auth/provider/exchange",
    userInfoUrl: "https://api.agentastic.ai/v1/user/profile",
    refreshUrl: "https://auth.agentastic.ai/auth/v1/token?grant_type=refresh_token",
    supabaseAnonKey: AGENTASTIC_SUPABASE_ANON_KEY,
    // The signup page only accepts loopback callbacks on 127.0.0.1 (not localhost)
    // for the CLI flow (agent_flow=3), so the modal must use this origin.
    callbackHost: "127.0.0.1",
    callbackPath: "/callback",
    // Access tokens live ~16h in this build; the refresh token rotates on use.
    refreshLeadMs: 300000,
    refresh: { encoding: "json" },
  },
};
