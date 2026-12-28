use chrono::NaiveDate;
use serde::Serialize;

use super::promo::{Promo, Tier};

/// Dashboard category assigned to a provider.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Category {
    #[serde(rename = "oauth")]
    OAuth,
    #[serde(rename = "freeTier")]
    FreeTier,
    #[serde(rename = "free")]
    Free,
    #[serde(rename = "apikey")]
    ApiKey,
    #[serde(rename = "webCookie")]
    WebCookie,
    #[serde(rename = "custom")]
    Custom,
}

/// Credential style presented for a provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum AuthType {
    #[serde(rename = "apikey")]
    ApiKey,
    #[serde(rename = "cookie")]
    Cookie,
    #[serde(rename = "none")]
    None,
    #[serde(rename = "oauth")]
    OAuth,
}

/// Credential entry options supported by a provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum AuthMode {
    #[serde(rename = "apikey")]
    ApiKey,
    #[serde(rename = "oauth")]
    OAuth,
}

/// Specialized credential form rendered by the dashboard.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum CredentialForm {
    #[serde(rename = "aws")]
    Aws,
}

/// Supported live model catalog source.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum FetcherKind {
    #[serde(rename = "airforce-free")]
    AirforceFree,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "commandcode-all")]
    CommandcodeAll,
    #[serde(rename = "commandcode-free")]
    CommandcodeFree,
    #[serde(rename = "free-pi")]
    FreePi,
    #[serde(rename = "mimo-free")]
    MimoFree,
    #[serde(rename = "minimax-code")]
    MinimaxCode,
    #[serde(rename = "nous-free")]
    NousFree,
    #[serde(rename = "openai")]
    Openai,
    #[serde(rename = "opencode-free")]
    OpencodeFree,
    #[serde(rename = "opencode-go")]
    OpencodeGo,
    #[serde(rename = "openrouter-free")]
    OpenrouterFree,
    #[serde(rename = "vercel-free")]
    VercelFree,
}

/// Provider service capability.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum ServiceKind {
    #[serde(rename = "llm")]
    Llm,
    #[serde(rename = "embedding")]
    Embedding,
    #[serde(rename = "image")]
    Image,
    #[serde(rename = "imageToText")]
    ImageToText,
    #[serde(rename = "stt")]
    Stt,
    #[serde(rename = "systemone")]
    Systemone,
    #[serde(rename = "tts")]
    Tts,
    #[serde(rename = "video")]
    Video,
    #[serde(rename = "web")]
    Web,
    #[serde(rename = "webFetch")]
    WebFetch,
    #[serde(rename = "webSearch")]
    WebSearch,
}

/// Live model catalog source and URL.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fetcher {
    pub url: &'static str,
    #[serde(rename = "type")]
    pub kind: FetcherKind,
}

/// Dashboard notice displayed with provider setup details.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_url: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signup_url: Option<&'static str>,
}

/// Region offered in provider setup.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Region {
    pub id: &'static str,
    pub label: &'static str,
}

/// Display metadata and UI-facing behavior for one provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub alias: &'static str,
    pub category: Category,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_type: Option<AuthType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<&'static str>,
    #[serde(skip_serializing_if = "is_zero")]
    pub priority: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'static str>,
    #[serde(skip_serializing_if = "is_false")]
    pub no_auth: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub hidden: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub usage: bool,
    #[serde(skip_serializing_if = "is_empty")]
    pub auth_modes: &'static [AuthMode],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_hint: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_form: Option<CredentialForm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_optional_with: Option<&'static str>,
    #[serde(skip_serializing_if = "is_false")]
    pub passthrough_models: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub media_priority: u32,
    #[serde(skip_serializing_if = "is_empty")]
    pub service_kinds: &'static [ServiceKind],
    #[serde(skip_serializing_if = "is_empty")]
    pub hidden_kinds: &'static [ServiceKind],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<Notice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_fetcher: Option<Fetcher>,
    #[serde(skip_serializing_if = "is_empty")]
    pub regions: &'static [Region],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_region: Option<&'static str>,
    /// Filled from the hand-written table in `promo.rs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promo: Option<Promo>,
}

const fn is_false(value: &bool) -> bool {
    !*value
}
const fn is_zero(value: &u32) -> bool {
    *value == 0
}
const fn is_empty<T>(value: &&[T]) -> bool {
    value.is_empty()
}

impl ProviderMeta {
    pub const EMPTY: Self = Self {
        id: "",
        name: "",
        alias: "",
        category: Category::ApiKey,
        auth_type: None,
        color: None,
        icon: None,
        priority: 0,
        description: None,
        no_auth: false,
        hidden: false,
        usage: false,
        auth_modes: &[],
        auth_hint: None,
        credential_form: None,
        api_key_optional_with: None,
        passthrough_models: false,
        media_priority: 0,
        service_kinds: &[],
        hidden_kinds: &[],
        website: None,
        notice: None,
        models_fetcher: None,
        regions: &[],
        default_region: None,
        promo: None,
    };

    /// Free categories and free plans stay free; otherwise a promo counts while it runs.
    pub fn tier(&self, today: NaiveDate) -> Tier {
        if matches!(self.category, Category::Free | Category::FreeTier)
            || super::promo::FREE_TIER.contains(&self.id)
        {
            Tier::Free
        } else if self.promo.is_some_and(|promo| promo.running(today)) {
            Tier::Promo
        } else {
            Tier::Standard
        }
    }
}

/// UI-facing category section order.
pub const CATEGORY_ORDER: &[Category] = &[
    Category::Custom,
    Category::OAuth,
    Category::FreeTier,
    Category::Free,
    Category::ApiKey,
    Category::WebCookie,
];
