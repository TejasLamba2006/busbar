//! Live speech over WebSocket. The client speaks the provider's own protocol; Busbar holds the
//! account key, pins the model the calling key was checked for, and relays frames both ways.

use std::{
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    Extension, Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{self, WebSocket, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header},
    response::Response,
    routing::get,
};
use busbar_auth::{AuthenticatedApiKey, middleware::ratelimit::KeySlot};
use busbar_chat::account_limit::{self, Entry, InFlight};
use busbar_db::repo::ProviderConnection;
use futures::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use tokio::{net::TcpStream, sync::watch, time::Instant};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{
        self, Message,
        client::IntoClientRequest,
        protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode},
    },
};

use super::super::{
    error_json::json_error,
    forward::model_access_denied,
    guard::{Reach, check_literal_host},
    meter::LiveRow,
    speech_vendors, stt,
};
use crate::ApiState;

/// Soniox takes up to 2 MB of audio in one message.
const CLIENT_MESSAGE_LIMIT: usize = 4 << 20;
/// Speech comes back as base64 inside JSON.
const PROVIDER_MESSAGE_LIMIT: usize = 16 << 20;
/// Longer than the providers' own idle limits (20 seconds to 3 minutes by default).
const IDLE: Duration = Duration::from_secs(600);
/// A side that takes no frame for this long is gone.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

type Upstream = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Shutdown = tokio::sync::broadcast::Receiver<()>;

/// Adds the model to a message the provider would otherwise read with a model of its own choice.
type Inject = fn(&mut Map<String, Value>, &str) -> bool;

struct Endpoint {
    provider: &'static str,
    kind: &'static str,
    /// The models served at this address; empty for every model of the provider.
    models: &'static [&'static str],
    path: &'static str,
    /// Header and value prefix of the account key.
    auth: (&'static str, &'static str),
    /// The query parameter that names the model, when the provider reads it there.
    model_query: Option<&'static str>,
    inject: Option<Inject>,
    /// Query parameters of the client that go to the provider. Any other one is refused.
    params: &'static [&'static str],
}

fn set_missing(message: &mut Map<String, Value>, model: &str) -> bool {
    if message.contains_key("model") {
        return false;
    }
    message.insert("model".into(), model.into());
    true
}

fn soniox_stt_start(message: &mut Map<String, Value>, model: &str) -> bool {
    !message.contains_key("type") && set_missing(message, model)
}

fn soniox_tts_start(message: &mut Map<String, Value>, model: &str) -> bool {
    !["text", "text_end", "cancel", "keep_alive"].iter().any(|key| message.contains_key(*key))
        && set_missing(message, model)
}

/// Smallest picks a model from the voice when none is named.
fn smallest_tts_text(message: &mut Map<String, Value>, model: &str) -> bool {
    ["text", "voice_id", "context_id"].iter().any(|key| message.contains_key(*key)) && set_missing(message, model)
}

fn sarvam_tts_config(message: &mut Map<String, Value>, model: &str) -> bool {
    message.get("type").and_then(Value::as_str) == Some("config")
        && message.get_mut("data").and_then(Value::as_object_mut).is_some_and(|data| set_missing(data, model))
}

const BEARER: (&str, &str) = ("authorization", "Bearer ");
const SARVAM: (&str, &str) = ("api-subscription-key", "");
const ELEVENLABS: (&str, &str) = ("xi-api-key", "");

const ELEVENLABS_TTS_PARAMS: &[&str] = &[
    "language_code", "enable_logging", "output_format", "inactivity_timeout", "sync_alignment",
    "auto_mode", "apply_text_normalization", "seed", "enable_ssml_parsing",
];

static ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        provider: "soniox", kind: "stt", models: &["stt-rt-v6"], path: "/transcribe-websocket", auth: BEARER,
        model_query: None, inject: Some(soniox_stt_start), params: &[],
    },
    Endpoint {
        provider: "soniox", kind: "tts", models: &[], path: "/tts-websocket", auth: BEARER,
        model_query: None, inject: Some(soniox_tts_start), params: &[],
    },
    Endpoint {
        provider: "smallest", kind: "stt", models: &["pulse"], path: "/waves/v1/stt/live", auth: BEARER,
        model_query: Some("model"), inject: None,
        params: &[
            "language", "encoding", "sample_rate", "word_timestamps", "sentence_timestamps", "diarize",
            "redact_pii", "redact_pci", "emotion_detection", "gender_detection", "keywords",
            "itn_normalize", "no_format_delay", "eou_timeout_ms", "endpointing", "finalize_on_words",
            "max_words", "format", "vad_events", "timeout",
        ],
    },
    Endpoint {
        provider: "smallest", kind: "tts", models: &[], path: "/waves/v1/tts/live", auth: BEARER,
        model_query: None, inject: Some(smallest_tts_text), params: &["timeout"],
    },
    Endpoint {
        provider: "sarvam", kind: "stt", models: &["saaras:v4", "saaras:v3-realtime"],
        path: "/speech-to-text-realtime/ws", auth: SARVAM, model_query: Some("model"), inject: None,
        params: &[
            "language_code", "stream_type", "mode", "prompt", "keyterms", "endpointing", "encoding",
            "sample_rate", "return_timestamps", "timestamp_granularity", "threshold",
            "prefix_padding_ms", "silence_duration_ms", "min_speech_duration_ms",
        ],
    },
    Endpoint {
        provider: "sarvam", kind: "stt", models: &["saaras:v3", "saarika:v2.5"],
        path: "/speech-to-text/ws", auth: SARVAM, model_query: Some("model"), inject: None,
        params: &[
            "language-code", "mode", "keyterms", "sample_rate", "high_vad_sensitivity",
            "positive_speech_threshold", "negative_speech_threshold", "min_speech_frames",
            "first_turn_min_speech_frames", "negative_frames_count", "negative_frames_window",
            "start_speech_volume_threshold", "interrupt_min_speech_frames", "pre_speech_pad_frames",
            "num_initial_ignored_frames", "vad_signals", "flush_signal", "input_audio_codec",
        ],
    },
    Endpoint {
        provider: "sarvam", kind: "stt", models: &["dictate-v1"], path: "/v2/dictate/ws", auth: SARVAM,
        model_query: Some("model"), inject: None,
        params: &[
            "language_code", "mode", "endpointing", "stream_type", "encoding", "sample_rate",
            "return_timestamps", "threshold", "min_speech_duration_ms", "silence_duration_ms",
            "prefix_padding_ms",
        ],
    },
    Endpoint {
        provider: "sarvam", kind: "tts", models: &[], path: "/text-to-speech/ws", auth: SARVAM,
        model_query: Some("model"), inject: Some(sarvam_tts_config), params: &["send_completion_event"],
    },
    Endpoint {
        provider: "elevenlabs", kind: "stt", models: &["scribe_v2_realtime", "scribe_v3_live"], path: "/v1/speech-to-text/realtime",
        auth: ELEVENLABS, model_query: Some("model_id"), inject: None,
        params: &[
            "audio_format", "num_channels", "use_multi_channel", "language_code", "secondary_languages",
            "commit_strategy", "end_of_turn_threshold", "eager_end_of_turn_threshold",
            "end_of_turn_silence_ms", "vad_threshold", "vad_silence_threshold_secs",
            "min_speech_duration_ms", "min_silence_duration_ms", "include_timestamps",
            "include_language_detection", "keyterms", "no_verbatim", "multilang_mode", "diarize",
            "infer_speaker_names", "entity_detection", "entity_redaction", "entity_redaction_mode",
            "transcript_edit", "filter_background_audio", "keepalive_interval_ms", "enable_logging",
        ],
    },
    // The v3 and v4 models speak on the dialogue socket only; voices are named in the messages.
    Endpoint {
        provider: "elevenlabs", kind: "tts", models: &["eleven_v3", "eleven_v4", "eleven_v4_turbo"],
        path: "/v1/text-to-dialogue/stream-input", auth: ELEVENLABS, model_query: Some("model_id"),
        inject: None,
        params: &[
            "output_format", "language_code", "sync_alignment", "apply_text_normalization", "seed",
            "enable_logging",
        ],
    },
    Endpoint {
        provider: "elevenlabs", kind: "tts", models: &[], path: "/v1/text-to-speech/{voice}/stream-input",
        auth: ELEVENLABS, model_query: Some("model_id"), inject: None, params: ELEVENLABS_TTS_PARAMS,
    },
    Endpoint {
        provider: "deepgram", kind: "stt", models: &["nova-3", "nova-2"], path: "/v1/listen",
        auth: ("authorization", "Token "), model_query: Some("model"), inject: None,
        params: &[
            "channels", "detect_entities", "diarize", "dictation", "encoding", "endpointing", "extra",
            "interim_results", "keyterm", "keywords", "language", "language_hint", "mip_opt_out",
            "multichannel", "numerals", "profanity_filter", "punctuate", "redact", "replace",
            "sample_rate", "search", "smart_format", "tag", "utterance_end_ms", "vad_events",
        ],
    },
];

static OPEN_STREAMS: LazyLock<watch::Sender<usize>> = LazyLock::new(|| watch::Sender::new(0));

/// Resolves once every live stream has ended and written its usage row.
pub async fn live_streams_closed() {
    let _ = OPEN_STREAMS.subscribe().wait_for(|open| *open == 0).await;
}

struct Counted;

impl Counted {
    fn new() -> Self {
        OPEN_STREAMS.send_modify(|open| *open += 1);
        Self
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        OPEN_STREAMS.send_modify(|open| *open -= 1);
    }
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/audio/transcriptions/stream", get(transcriptions))
        .route("/v1/audio/transcriptions/stream", get(transcriptions))
        .route("/audio/speech/stream", get(speech))
        .route("/v1/audio/speech/stream", get(speech))
}

type Upgrade = Result<WebSocketUpgrade, WebSocketUpgradeRejection>;

async fn transcriptions(
    State(state): State<ApiState>,
    uri: Uri,
    headers: HeaderMap,
    key: Option<Extension<AuthenticatedApiKey>>,
    slot: Option<Extension<KeySlot>>,
    upgrade: Upgrade,
) -> Response {
    open(state, "stt", "/v1/audio/transcriptions/stream", uri, headers, key, slot, upgrade).await
}

async fn speech(
    State(state): State<ApiState>,
    uri: Uri,
    headers: HeaderMap,
    key: Option<Extension<AuthenticatedApiKey>>,
    slot: Option<Extension<KeySlot>>,
    upgrade: Upgrade,
) -> Response {
    open(state, "tts", "/v1/audio/speech/stream", uri, headers, key, slot, upgrade).await
}

/// `api_key`, `xi-api-key`, `Authorization` and their spellings. Upper then lower case, so that a
/// letter such as `ſ` that a provider folds to `s` cannot slip through.
fn normalized(name: &str) -> String {
    name.to_uppercase().to_lowercase().replace('-', "_")
}

fn is_credential(name: &str) -> bool {
    matches!(
        name,
        "api_key" | "apikey" | "xi_api_key" | "authorization" | "token" | "access_token"
            | "single_use_token" | "api_subscription_key"
    )
}

#[allow(clippy::too_many_arguments)] // The extractors of the two routes, handed on unchanged.
async fn open(
    state: ApiState,
    kind: &'static str,
    route: &'static str,
    uri: Uri,
    headers: HeaderMap,
    key: Option<Extension<AuthenticatedApiKey>>,
    slot: Option<Extension<KeySlot>>,
    upgrade: Upgrade,
) -> Response {
    let key = key.map(|Extension(key)| key.0);
    // Browsers apply no CORS to WebSockets: without a key, any website could spend the accounts.
    if key.is_none() && !busbar_auth::same_origin(&headers) {
        return json_error(StatusCode::FORBIDDEN, "Origin not allowed");
    }
    let query: Vec<(String, String)> = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect();
    let Some((_, requested)) = query.iter().find(|(name, value)| name == "model" && !value.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "missing model: add ?model=<provider>/<model>");
    };
    let mut row = LiveRow::new(state.clone(), key.clone(), headers.clone(), route, kind, requested);
    match prepare(&state, kind, requested, &query, &headers, key.as_ref(), upgrade, &mut row).await {
        Ok((upgrade, session, upstream, shutdown)) => upgrade
            .max_message_size(CLIENT_MESSAGE_LIMIT)
            .max_frame_size(CLIENT_MESSAGE_LIMIT)
            .on_upgrade(move |client| async move {
                let _slot = slot;
                session.run(row, client, upstream, shutdown).await;
            }),
        Err(refusal) => row.refuse(refusal).await,
    }
}

/// Everything that can refuse a stream, up to an open provider socket.
#[allow(clippy::too_many_arguments, clippy::result_large_err)] // One request's inputs; the error is the HTTP answer.
async fn prepare(
    unscoped: &ApiState,
    kind: &'static str,
    requested: &str,
    query: &[(String, String)],
    headers: &HeaderMap,
    key: Option<&busbar_db::repo::ApiKey>,
    upgrade: Upgrade,
    row: &mut LiveRow,
) -> Result<(WebSocketUpgrade, Session, Upstream, Shutdown), Response> {
    let state = unscoped.scoped(key);
    let bad = |message: String| json_error(StatusCode::BAD_REQUEST, message);
    let memo = state.chat.request_memo();
    if let Some(denied) = model_access_denied(&state, &memo, key, kind, requested) {
        return Err(denied);
    }
    let target = busbar_chat::resolution::resolve_model_for_request(&state.chat, requested, &memo)
        .map_err(|error| bad(error.to_string()))?;
    if !target.combo_models.is_empty() {
        return Err(bad("a live stream takes one provider and model, not a combo".into()));
    }
    let provider = busbar_providers::models::resolve_provider_alias(&target.provider);
    let model = target.model.as_str();
    row.target(provider, model);
    let rows = || ENDPOINTS.iter().filter(move |endpoint| endpoint.kind == kind);
    if !rows().any(|endpoint| endpoint.provider == provider) {
        let mut live: Vec<&str> = rows().map(|endpoint| endpoint.provider).collect();
        live.dedup();
        return Err(bad(format!(
            "{} has no live {kind} endpoint; these providers have one: {}",
            busbar_chat::resolution::public_provider_name(&state.repo, provider),
            live.join(", ")
        )));
    }
    let custom = state.repo.get_custom_models().unwrap_or_default().into_iter().any(|custom| {
        custom.id == model
            && custom.model_type.eq_ignore_ascii_case(kind)
            && busbar_providers::models::resolve_provider_alias(&custom.provider_alias) == provider
    });
    if !custom && busbar_providers::models::provider_model_kind(provider, model) != Some(kind) {
        return Err(bad(format!("unknown {kind} model for {provider}: {model}")));
    }
    let mine = || rows().filter(move |endpoint| endpoint.provider == provider);
    let listed = mine().find(|endpoint| endpoint.models.is_empty() || endpoint.models.contains(&model));
    // A model the operator added goes to the provider's first live address.
    let Some(endpoint) = listed.or_else(|| mine().next().filter(|_| custom)) else {
        return Err(bad(format!("{provider} has no live endpoint for {model}")));
    };

    let mut path = endpoint.path.to_owned();
    let mut extra = Vec::new();
    for (name, value) in query {
        match name.as_str() {
            "model" | "key" | "apiKey" => {}
            name if is_credential(&normalized(name)) => {}
            "voice" if path.contains("{voice}") => {
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) {
                    return Err(bad("voice must be a voice id".into()));
                }
                path = path.replace("{voice}", value);
            }
            "multi" if provider == "elevenlabs" && kind == "tts" => {
                if value == "true" {
                    path = path.replace("/stream-input", "/multi-stream-input");
                }
            }
            name if endpoint.params.contains(&name) => extra.push((name, value.as_str())),
            name => return Err(bad(format!("unsupported query parameter for {provider}: {name}"))),
        }
    }
    if path.contains("{voice}") {
        return Err(bad("missing voice: add ?voice=<voice id>".into()));
    }

    let upgrade = upgrade.map_err(|_| json_error(StatusCode::UPGRADE_REQUIRED, "this is a WebSocket endpoint"))?;
    let shutdown = state.shutdown.subscribe();
    if state.draining.load(Ordering::SeqCst) {
        return Err(json_error(StatusCode::SERVICE_UNAVAILABLE, "the server is restarting"));
    }
    let pinned = stt::pinned_id(headers, &target.connection_id);
    let connections = stt::rotation(&state, provider, kind, pinned, model).map_err(|error| {
        // The selector's own message can name an account.
        json_error(error.status, format!("no account of {provider} can take this request now"))
    })?;
    let mut refusal = None;
    let mut full = false;
    for connection in connections {
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let credential = stt::credential(&data).to_owned();
        if credential.is_empty() {
            refusal = Some(json_error(StatusCode::UNAUTHORIZED, format!("no API key found for {provider}")));
            continue;
        }
        let place = match account_limit::enter(&connection) {
            Entry::Unlimited => None,
            Entry::Entered(place) => Some(place),
            Entry::Full(_) => {
                full = true;
                continue;
            }
        };
        row.connection(&connection.id);
        let url = match upstream_url(endpoint, &data, &path, model, &extra) {
            Ok(url) => url,
            Err(message) => {
                refusal = Some(json_error(StatusCode::BAD_GATEWAY, message));
                continue;
            }
        };
        let mut secrets = vec![credential.clone()];
        secrets.extend(url.host_str().map(str::to_owned));
        // A very short account name would blank ordinary words.
        secrets.extend([&connection.name, &connection.email].into_iter().flatten().filter(|s| s.len() >= 4).cloned());
        match dial(&state, endpoint, &data, &credential, &url).await {
            Ok(upstream) => {
                let session = Session {
                    state: unscoped.clone(),
                    endpoint,
                    connection,
                    model: model.to_owned(),
                    secrets,
                    _place: place,
                    _counted: Counted::new(),
                };
                return Ok((upgrade, session, upstream, shutdown));
            }
            Err(Dial::Unreachable(message)) => {
                refusal = Some(json_error(StatusCode::BAD_GATEWAY, message));
            }
            Err(Dial::Refused { status, body }) => {
                let text = String::from_utf8_lossy(&body[..body.len().min(500)]).into_owned();
                let retryable = stt::lock_on_failure(&state, &connection, model, status.as_u16(), &text, &body);
                let shown = redacted(&text, &secrets).unwrap_or(text);
                refusal = Some(json_error(
                    if status.is_client_error() { status } else { StatusCode::BAD_GATEWAY },
                    format!("{provider} refused the live connection (HTTP {}): {shown}", status.as_u16()),
                ));
                if !retryable {
                    break;
                }
            }
        }
        if pinned.is_some() {
            break;
        }
    }
    Err(refusal.unwrap_or_else(|| {
        if full {
            let mut response = json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "Every account of this provider is at its limit of concurrent requests. Try again shortly.",
            );
            response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            response
        } else {
            json_error(StatusCode::NOT_FOUND, format!("no active connections for provider: {provider}"))
        }
    }))
}

fn upstream_url(
    endpoint: &Endpoint,
    data: &Value,
    path: &str,
    model: &str,
    extra: &[(&str, &str)],
) -> Result<url::Url, &'static str> {
    let root = match endpoint.provider {
        "deepgram" => super::connection_root(data).unwrap_or("https://api.deepgram.com").to_owned(),
        provider => speech_vendors::root(provider, data),
    };
    // Soniox streams from its own hosts, in every region. A custom address stays as it is.
    let root = match (endpoint.provider, endpoint.kind) {
        ("soniox", kind) if root.ends_with(".soniox.com") => root.replacen("://api.", &format!("://{kind}-rt."), 1),
        _ => root,
    };
    let invalid = "the account has an unusable base URL";
    let mut url = url::Url::parse(&format!("{root}{path}")).map_err(|_| invalid)?;
    let scheme = match url.scheme() {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        _ => return Err(invalid),
    };
    url.set_scheme(scheme).map_err(|()| invalid)?;
    if endpoint.model_query.is_some() || !extra.is_empty() {
        let mut pairs = url.query_pairs_mut();
        if let Some(name) = endpoint.model_query {
            pairs.append_pair(name, model);
        }
        pairs.extend_pairs(extra);
    }
    Ok(url)
}

enum Dial {
    Refused { status: StatusCode, body: Vec<u8> },
    Unreachable(&'static str),
}

async fn dial(
    state: &ApiState,
    endpoint: &Endpoint,
    data: &Value,
    credential: &str,
    url: &url::Url,
) -> Result<Upstream, Dial> {
    const PROXIED: &str = "a live stream cannot use a proxy; refusing to connect direct";
    let egress = busbar_chat::egress::resolve_call_egress(&state.repo, endpoint.provider, &data.to_string(), url.as_str())
        .map_err(|_| Dial::Unreachable(PROXIED))?;
    if !matches!(egress.route, busbar_chat::egress::Route::Direct)
        || busbar_executor::egress::outbound_proxy_claims(url.as_str())
    {
        return Err(Dial::Unreachable(PROXIED));
    }
    let reach = Reach::for_connection(data.get("allowPrivateNetworking").and_then(Value::as_bool) == Some(true), false);
    check_literal_host(url, reach).map_err(|_| Dial::Unreachable("the account's address is not allowed"))?;

    let failed = || Dial::Unreachable("could not connect to the provider");
    let host = url.host_str().ok_or_else(failed)?.trim_matches(['[', ']']);
    let port = url.port_or_known_default().ok_or_else(failed)?;
    let mut request = url.as_str().into_client_request().map_err(|_| failed())?;
    let (name, prefix) = endpoint.auth;
    let mut value = HeaderValue::from_str(&format!("{prefix}{credential}")).map_err(|_| failed())?;
    value.set_sensitive(true);
    request.headers_mut().insert(HeaderName::from_static(name), value);
    let config = WebSocketConfig::default()
        .max_message_size(Some(PROVIDER_MESSAGE_LIMIT))
        .max_frame_size(Some(PROVIDER_MESSAGE_LIMIT));
    let connect = async {
        // Resolved here so the address that was vetted is the address that is dialled.
        let mut stream = None;
        for address in tokio::net::lookup_host((host, port)).await.map_err(|_| failed())? {
            if reach.admits(address.ip())
                && let Ok(connected) = TcpStream::connect(address).await
            {
                stream = Some(connected);
                break;
            }
        }
        let stream = stream.ok_or_else(failed)?;
        let _ = stream.set_nodelay(true);
        match tokio_tungstenite::client_async_tls_with_config(request, stream, Some(config), None).await {
            Ok((socket, _)) => Ok(socket),
            Err(tungstenite::Error::Http(response)) => Err(Dial::Refused {
                status: StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                body: response.body().clone().unwrap_or_default(),
            }),
            Err(_) => Err(failed()),
        }
    };
    tokio::time::timeout(CONNECT_TIMEOUT, connect).await.unwrap_or_else(|_| Err(failed()))
}

/// `text` with every secret blanked, `None` when it holds none.
fn redacted(text: &str, secrets: &[String]) -> Option<String> {
    let mut out: Option<String> = None;
    for secret in secrets {
        let current = out.as_deref().unwrap_or(text);
        if current.contains(secret.as_str()) {
            out = Some(current.replace(secret.as_str(), "[redacted]"));
        }
    }
    out
}

/// Removes credentials and writes the checked model over every other one, at any depth.
/// `shallow` marks the message itself and its `data` object, where `key` is a credential;
/// deeper down it is Soniox context data.
fn scrub(value: &mut Value, model: &str, shallow: bool) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, _| {
                let name = normalized(name);
                // A reconnect hands the client the provider's address.
                !(is_credential(&name) || name == "enable_reconnect" || (shallow && name == "key"))
            });
            for (name, value) in fields {
                let name = normalized(name);
                if matches!(name.as_str(), "model" | "model_id" | "modelid" | "model_name") {
                    *value = model.into();
                } else {
                    scrub(value, model, name == "data");
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub(item, model, false);
            }
        }
        _ => {}
    }
}

/// What goes upstream for one JSON message of the client. It is always written out again from
/// what was checked: a provider must not read a repeated key differently.
struct Guarded {
    message: String,
    /// Characters of text to be spoken.
    characters: usize,
}

fn guard(endpoint: &Endpoint, model: &str, mut message: Value) -> Result<Guarded, &'static str> {
    if message["type"].as_str() == Some("reconnect") {
        return Err("reconnect is not relayed, open a new stream");
    }
    scrub(&mut message, model, true);
    let Some(fields) = message.as_object_mut() else {
        return Err("only JSON text messages are relayed");
    };
    if let Some(inject) = endpoint.inject {
        inject(fields, model);
    }
    let characters = if endpoint.kind == "tts" {
        let inputs = message["inputs"].as_array().into_iter().flatten().map(|input| &input["text"]);
        [&message["text"], &message["data"]["text"]]
            .into_iter()
            .chain(inputs)
            .filter_map(Value::as_str)
            .map(|text| text.chars().count())
            .sum()
    } else {
        0
    };
    Ok(Guarded { message: message.to_string(), characters })
}

/// A binary frame a provider could read as a message; `Ok(None)` is audio. Speech synthesis
/// takes no audio, so there every frame is a message.
fn binary_message(kind: &str, bytes: &[u8]) -> Result<Option<Value>, &'static str> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let object = bytes.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{');
    if kind != "tts" && !object {
        return Ok(None);
    }
    match serde_json::from_slice(bytes) {
        Ok(message) => Ok(Some(message)),
        // Audio that begins with `{` is not text all the way through.
        Err(_) if kind != "tts" && std::str::from_utf8(bytes).is_err() => Ok(None),
        Err(_) => Err("only JSON messages and audio are relayed"),
    }
}

enum End {
    ClientClosed,
    ClientGone,
    Refused(&'static str),
    ProviderClosed(Option<(u16, String)>),
    ProviderLost,
    Idle,
    Shutdown,
}

#[derive(Default)]
struct Traffic {
    client_bytes: AtomicU64,
    provider_bytes: AtomicU64,
    characters: AtomicU64,
    /// Milliseconds after the start at which the last frame arrived.
    last: AtomicU64,
    /// The status in the provider's last error message.
    error: AtomicU64,
}

struct Session {
    state: ApiState,
    endpoint: &'static Endpoint,
    connection: ProviderConnection,
    model: String,
    /// Never shown to the client: credential, provider host, account name and email.
    secrets: Vec<String>,
    _place: Option<InFlight>,
    // Last, so the row is written before the shutdown stops waiting for this stream.
    _counted: Counted,
}

fn text_message(bytes: axum::body::Bytes) -> Option<ws::Message> {
    ws::Utf8Bytes::try_from(bytes).ok().map(ws::Message::Text)
}

fn client_close(code: u16, reason: &str) -> ws::Message {
    // A close frame holds 123 bytes of reason.
    let mut end = reason.len().min(123);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    let reason = &reason[..end];
    ws::Message::Close(Some(ws::CloseFrame { code, reason: reason.into() }))
}

fn provider_close(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: reason.into() }))
}

async fn within<F: Future<Output = Result<(), E>>, E>(send: F) -> bool {
    matches!(tokio::time::timeout(WRITE_TIMEOUT, send).await, Ok(Ok(())))
}

impl Session {
    async fn run(self, row: LiveRow, client: WebSocket, upstream: Upstream, mut shutdown: Shutdown) {
        let started = Instant::now();
        let traffic = Traffic::default();
        let (mut to_client, mut from_client) = client.split();
        let (mut to_provider, mut from_provider) = upstream.split();
        let touch = || {
            let now = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            traffic.last.store(now, Ordering::Relaxed);
        };

        // Each direction waits only for its own reader, so a slow side slows its sender and
        // nothing is queued here.
        let upward = async {
            while let Some(Ok(message)) = from_client.next().await {
                touch();
                let forward = match message {
                    // Soniox ends a stream with an empty text frame.
                    ws::Message::Text(text) if text.is_empty() => Message::Text("".into()),
                    ws::Message::Text(text) => {
                        traffic.client_bytes.fetch_add(text.len() as u64, Ordering::Relaxed);
                        let Ok(message) = serde_json::from_str::<Value>(&text) else {
                            return End::Refused("only JSON text messages are relayed");
                        };
                        match self.checked(message, &traffic) {
                            Ok(message) => Message::Text(message.into()),
                            Err(reason) => return End::Refused(reason),
                        }
                    }
                    ws::Message::Binary(bytes) => {
                        traffic.client_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        match binary_message(self.endpoint.kind, &bytes) {
                            Ok(Some(message)) => match self.checked(message, &traffic) {
                                Ok(message) => Message::Binary(message.into()),
                                Err(reason) => return End::Refused(reason),
                            },
                            Ok(None) => Message::Binary(bytes),
                            Err(reason) => return End::Refused(reason),
                        }
                    }
                    ws::Message::Ping(payload) => Message::Ping(payload),
                    ws::Message::Pong(payload) => Message::Pong(payload),
                    ws::Message::Close(frame) => {
                        let close = Message::Close(frame.map(|frame| CloseFrame {
                            code: CloseCode::from(frame.code),
                            reason: frame.reason.as_str().into(),
                        }));
                        within(to_provider.send(close)).await;
                        return End::ClientClosed;
                    }
                };
                if !within(to_provider.send(forward)).await {
                    return End::ProviderLost;
                }
            }
            End::ClientGone
        };
        let downward = async {
            while let Some(Ok(message)) = from_provider.next().await {
                touch();
                let forward = match message {
                    Message::Text(text) => {
                        traffic.provider_bytes.fetch_add(text.len() as u64, Ordering::Relaxed);
                        self.note_error(&text, &traffic);
                        // An error message is blanked of everything; a transcript only of the key.
                        let hidden = if text.contains("error") { &self.secrets[..] } else { &self.secrets[..1] };
                        match redacted(&text, hidden) {
                            Some(clean) => ws::Message::Text(clean.into()),
                            None => match text_message(text.into()) {
                                Some(message) => message,
                                None => return End::ProviderLost,
                            },
                        }
                    }
                    Message::Binary(bytes) => {
                        traffic.provider_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        ws::Message::Binary(bytes)
                    }
                    Message::Ping(payload) => ws::Message::Ping(payload),
                    Message::Pong(payload) => ws::Message::Pong(payload),
                    Message::Close(frame) => {
                        return End::ProviderClosed(frame.map(|frame| {
                            let reason = redacted(&frame.reason, &self.secrets)
                                .unwrap_or_else(|| frame.reason.as_str().to_owned());
                            (u16::from(frame.code), reason)
                        }));
                    }
                    Message::Frame(_) => continue,
                };
                if !within(to_client.send(forward)).await {
                    return End::ClientGone;
                }
            }
            End::ProviderLost
        };
        let idle = async {
            loop {
                let last = Duration::from_millis(traffic.last.load(Ordering::Relaxed));
                let deadline = started + last + IDLE;
                if Instant::now() >= deadline {
                    return End::Idle;
                }
                tokio::time::sleep_until(deadline).await;
            }
        };
        let end = tokio::select! {
            end = upward => end,
            end = downward => end,
            end = idle => end,
            _ = shutdown.recv() => End::Shutdown,
        };

        // The row first: a shutdown must not lose it to a peer that is slow to close.
        self.settle(row, &end, &traffic, started.elapsed());
        match end {
            // Flushes the answer to the client's close frame.
            End::ClientClosed => {
                within(to_client.close()).await;
            }
            End::ClientGone => {
                within(to_provider.send(provider_close(1001, "client disconnected"))).await;
                // Only an oversized or broken message leaves a client that can still read.
                within(to_client.send(client_close(1008, "the message could not be accepted"))).await;
            }
            End::Refused(reason) => {
                within(to_client.send(client_close(1008, reason))).await;
                within(to_provider.send(provider_close(1000, ""))).await;
            }
            End::ProviderClosed(frame) => {
                let close = match frame {
                    Some((code, reason)) if CloseCode::from(code).is_allowed() => client_close(code, &reason),
                    _ => ws::Message::Close(None),
                };
                within(to_client.send(close)).await;
                // Flushes the answer to the provider's close frame.
                within(to_provider.close()).await;
            }
            End::ProviderLost => {
                within(to_client.send(client_close(1011, "the provider connection was lost"))).await;
            }
            End::Idle => {
                within(to_client.send(client_close(1001, "idle for too long"))).await;
                within(to_provider.send(provider_close(1000, ""))).await;
            }
            End::Shutdown => {
                within(to_client.send(client_close(1001, "the server is shutting down"))).await;
                within(to_provider.send(provider_close(1001, ""))).await;
            }
        }
    }

    fn checked(&self, message: Value, traffic: &Traffic) -> Result<String, &'static str> {
        let guarded = guard(self.endpoint, &self.model, message)?;
        traffic.characters.fetch_add(guarded.characters as u64, Ordering::Relaxed);
        Ok(guarded.message)
    }

    /// A provider that accepts the handshake with a bad or exhausted key says so in a message;
    /// the account is cooled down as it would be for the same HTTP status.
    fn note_error(&self, text: &str, traffic: &Traffic) {
        // shortcut: only Soniox's `error_code` is read; ElevenLabs and Smallest errors inside an open
        // stream cool nothing down, add their shapes when a live run shows them.
        if !text.contains("\"error_code\"") {
            return;
        }
        let Some(status) = serde_json::from_str::<Value>(text).ok().and_then(|v| v["error_code"].as_u64()) else {
            return;
        };
        traffic.error.store(status, Ordering::Relaxed);
        if let status @ (401 | 402 | 429) = status {
            stt::lock_on_failure(&self.state, &self.connection, &self.model, status as u16, text, text.as_bytes());
        }
    }

    fn settle(&self, row: LiveRow, end: &End, traffic: &Traffic, lasted: Duration) {
        let count = |value: &AtomicU64| value.load(Ordering::Relaxed);
        let provider_error = count(&traffic.error);
        let failure = match end {
            End::ClientGone => return row.canceled(),
            End::Refused(reason) => Some((StatusCode::BAD_REQUEST, (*reason).to_owned())),
            End::ProviderClosed(Some((code, reason))) if !matches!(code, 1000 | 1001 | 1005) => {
                Some((StatusCode::BAD_GATEWAY, format!("provider closed with {code}: {reason}")))
            }
            End::ProviderLost => Some((StatusCode::BAD_GATEWAY, "the provider connection was lost".to_owned())),
            _ if provider_error >= 400 => Some((
                u16::try_from(provider_error).ok().and_then(|s| StatusCode::from_u16(s).ok()).unwrap_or(StatusCode::BAD_GATEWAY),
                format!("the provider sent error {provider_error}"),
            )),
            _ => None,
        };
        match failure {
            Some((status, message)) => row.failed(status, &message),
            None => {
                stt::finish_success(&self.state, &self.connection, &self.model);
                row.succeeded(&json!({"live": {
                    "seconds": lasted.as_secs_f64(),
                    "characters": count(&traffic.characters),
                    "clientBytes": count(&traffic.client_bytes),
                    "providerBytes": count(&traffic.provider_bytes),
                }}));
            }
        }
    }
}

#[cfg(test)]
#[path = "speech_live_test.rs"]
mod tests;
