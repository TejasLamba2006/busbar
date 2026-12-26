//! Agentastic (api.agentastic.ai) constants shared by the registry, capabilities, executor and
//! OAuth code. Model ids and limits are Busbar 1.0.80's `open-sse/providers/registry/agentastic.js`.

/// Client identity the upstream expects, as sent by the Agentastic CLI.
pub const ORIGINATOR: &str = "agentastic-tui";
pub const USER_AGENT: &str = "agentastic-tui/0.28.1";
pub const RESPONSES_URL: &str = "https://api.agentastic.ai/v1/responses";
pub const MODELS_URL: &str = "https://api.agentastic.ai/v1/models";
pub const AUTHORIZE_URL: &str = "https://agentastic.com/signup";
pub const TOKEN_URL: &str = "https://api.agentastic.ai/v1/auth/provider/exchange";
pub const REFRESH_URL: &str = "https://auth.agentastic.ai/auth/v1/token?grant_type=refresh_token";
/// Public (anon) Supabase key embedded in the Agentastic client.
pub const SUPABASE_ANON_KEY: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6ImFkYWlqdmV3cm5sbGJ2dWlsYXZnIiwicm9sZSI6ImFub24iLCJpYXQiOjE3NDcwMTkyMDIsImV4cCI6MjA2MjU5NTIwMn0.UZiNOfW1I8D5AIqdp6GXyouxHdVKRsehc38vr4J2ZrU";

/// `(model id, context window, max output tokens)`.
pub static MODELS: &[(&str, u32, u32)] = &[
    ("agentastic:free", 1048576, 16384),
    ("agentastic:agent", 1050000, 128000),
    ("agentastic:fast", 1048576, 128000),
    ("agentastic:qwen", 1048576, 131072),
    ("agentastic:qwen-max", 1000000, 393216),
    ("agentastic:qwen-plus", 1000000, 131072),
    ("agentastic:qwen-dense", 1000000, 131072),
    ("agentastic:qwen-flash", 1000000, 131072),
    ("agentastic:fable", 1000000, 128000),
    ("agentastic:opus", 1000000, 128000),
    ("agentastic:sonnet", 1000000, 128000),
    ("agentastic:haiku", 1000000, 128000),
    ("agentastic:deepseek", 1048576, 384000),
    ("agentastic:deepseek-flash", 1048576, 131072),
    ("agentastic:deepseek-fast", 1048576, 131072),
    ("agentastic:flash", 1048576, 65536),
    ("agentastic:flash-lite", 1048576, 65536),
    ("agentastic:gemini", 1048576, 65536),
    ("agentastic:carbon", 1048576, 65536),
    ("agentastic:helium", 1048576, 65536),
    ("agentastic:hydrogen", 1048576, 65536),
    ("agentastic:gemma", 262144, 16384),
    ("agentastic:glm", 1048576, 131072),
    ("agentastic:glm-flash", 1048576, 131072),
    ("agentastic:muse-wonder", 1048576, 943718),
    ("agentastic:muse-spark", 1048576, 943718),
    ("agentastic:muse-spark-contributer", 1000000, 943718),
    ("agentastic:muse-ember", 1048576, 524288),
    ("agentastic:muse-glimmer", 1048576, 943718),
    ("agentastic:gpt-astra", 1050000, 128000),
    ("agentastic:gpt", 1050000, 128000),
    ("agentastic:gpt-terra", 1050000, 128000),
    ("agentastic:gpt-luna", 1050000, 128000),
    ("agentastic:grok", 500000, 450000),
    ("agentastic:ernie", 1024000, 921600),
    ("agentastic:seed-flash", 262144, 32768),
    ("agentastic:seed-2-lite", 262144, 235929),
    ("agentastic:nemo", 262144, 209715),
    ("agentastic:mistral-small", 262144, 209715),
    ("agentastic:mistral-medium", 262144, 209715),
    ("agentastic:nemotron-super", 1048576, 943718),
    ("agentastic:mistral", 1048576, 262144),
    ("agentastic:mistral-flash", 1048576, 262144),
    ("agentastic:minimax", 1000000, 524288),
    ("agentastic:minimax-3.1", 1048576, 524288),
    ("agentastic:ampersand", 1000000, 32768),
    ("agentastic:sonar", 127072, 114364),
    ("agentastic:sonar-pro", 200000, 8000),
    ("agentastic:xiaomi/mimo-v2.6-pro", 1048576, 131072),
    ("agentastic:hy", 1048576, 65536),
    ("agentastic:hy-flash", 1048576, 65536),
    ("agentastic:particle", 1048576, 128000),
    ("agentastic:fugu-ultra", 1000000, 128000),
    ("agentastic:fugu-max", 1000000, 128000),
    ("agentastic:ergo", 1048568, 131072),
    ("agentastic:step", 1000000, 64000),
    ("agentastic:inkling-2-mini", 1048576, 65536),
    ("agentastic:xiaomi/mimo-v2.6-flash-mopd", 1048576, 32768),
    ("agentastic:kimi", 1048576, 943718),
];

pub fn limits(model: &str) -> Option<(u32, u32)> {
    MODELS.iter().find(|row| row.0 == model).map(|row| (row.1, row.2))
}
