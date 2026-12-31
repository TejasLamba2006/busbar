//! Agent Client Protocol provider identity and credential-source hints.

/// ACP providers resolve credentials outside ordinary HTTP API-key forwarding.
pub fn is_acp_provider(provider: &str) -> bool {
    matches!(provider, "agy-acp" | "opencode-acp")
}

/// Antigravity ACP may resolve a referenced Antigravity account or copied tokens.
pub const AGY_ACP_PROVIDER: &str = "agy-acp";

/// OAuth token pair an agy-acp turn writes into its isolated account dir.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcpCredentials {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The connection carries no accessToken/refreshToken and no sourceConnection (Go `errNoACPCredentials`).
const NO_ACP_CREDENTIALS: &str =
    "agy-acp: connection carries no accessToken/refreshToken and no sourceConnection";

type StoredConnectionData = (String, serde_json::Map<String, serde_json::Value>);

fn field(data: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    data.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn parse_expiry(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&chrono::Utc))
}

/// Mirrors Go `OAuthConnectionData.IsExpired`: no expiry is never expired, an unparseable one
/// always is, otherwise a 60 s skew applies.
fn is_expired(expires_at: &str) -> bool {
    if expires_at.is_empty() {
        return false;
    }
    parse_expiry(expires_at)
        .is_none_or(|expiry| chrono::Utc::now() > expiry - chrono::Duration::seconds(60))
}

fn stored_data(
    state: &crate::ChatState,
    id: &str,
) -> Result<Option<StoredConnectionData>, String> {
    let Some(row) = state.repo.get_provider_connection_by_id(id).ok().flatten() else {
        return Ok(None);
    };
    // A connection another account owns is not this request's to load, however it was named.
    if !row.in_scope(state.client.as_ref()) {
        return Ok(None);
    }
    let data = serde_json::from_str(&row.data)
        .map_err(|_| format!("agy-acp: decode connection data of {id}"))?;
    Ok(Some((row.provider, data)))
}

/// Resolves the token pair for an agy-acp turn: `sourceConnection` references an antigravity
/// connection (refreshed on expiry); otherwise the connection's own tokens are used (Go
/// `resolveACPCredentials`).
pub async fn resolve_acp_credentials(
    state: &crate::ChatState,
    conn_data: &serde_json::Map<String, serde_json::Value>,
    connection_id: &str,
) -> Result<AcpCredentials, String> {
    let mut source = field(conn_data, "sourceConnection");
    if source.is_empty()
        && let Some(psd) = conn_data
            .get("providerSpecificData")
            .and_then(serde_json::Value::as_object)
    {
        source = field(psd, "sourceConnection");
    }
    if source.is_empty() {
        return own_credentials(state, conn_data, connection_id).await;
    }
    let owner = |data: &serde_json::Map<String, serde_json::Value>| {
        data.get("providerSpecificData")
            .and_then(|psd| psd.get("ownerKeyId"))
            .filter(|owner| !owner.is_null())
            .cloned()
    };
    // The source must belong to whoever owns the account that names it: a client's account
    // borrows no token of the operator's.
    let Some((provider, data)) =
        stored_data(state, &source)?.filter(|(_, data)| owner(data) == owner(conn_data))
    else {
        return Err(format!(
            "agy-acp: referenced antigravity connection {source:?} not found"
        ));
    };
    if provider != "antigravity" {
        return Err(format!(
            "agy-acp: source connection {source:?} is provider {provider:?}, want antigravity"
        ));
    }
    if field(&data, "refreshToken").is_empty() {
        return Err("agy-acp: source connection has no refresh token; re-login antigravity".into());
    }
    refresh_connection_oauth(state, &source, "source", data).await
}

async fn own_credentials(
    state: &crate::ChatState,
    conn_data: &serde_json::Map<String, serde_json::Value>,
    connection_id: &str,
) -> Result<AcpCredentials, String> {
    let inline = || AcpCredentials {
        access_token: field(conn_data, "accessToken"),
        refresh_token: field(conn_data, "refreshToken"),
        expires_at: parse_expiry(&field(conn_data, "expiresAt")),
    };
    let has_inline =
        !field(conn_data, "accessToken").is_empty() && !field(conn_data, "refreshToken").is_empty();
    if has_inline && (!is_expired(&field(conn_data, "expiresAt")) || connection_id.is_empty()) {
        return Ok(inline());
    }
    if connection_id.is_empty() {
        return Err(NO_ACP_CREDENTIALS.into());
    }
    let Some((_, stored)) = stored_data(state, connection_id)? else {
        return if has_inline {
            Ok(inline())
        } else {
            Err(NO_ACP_CREDENTIALS.into())
        };
    };
    if field(&stored, "refreshToken").is_empty() {
        return Err(NO_ACP_CREDENTIALS.into());
    }
    let credentials = refresh_connection_oauth(state, connection_id, "own", stored).await?;
    if credentials.access_token.is_empty() {
        return Err(NO_ACP_CREDENTIALS.into());
    }
    Ok(credentials)
}

/// Rotates an expired grant through the shared refresh entry, which persists the rotated pair so
/// the single-use refresh token never goes stale (Go `refreshACPConnectionOAuth`).
async fn refresh_connection_oauth(
    state: &crate::ChatState,
    id: &str,
    role: &str,
    mut data: serde_json::Map<String, serde_json::Value>,
) -> Result<AcpCredentials, String> {
    let mut access = field(&data, "accessToken");
    if is_expired(&field(&data, "expiresAt")) || access.is_empty() {
        let mode = if access.is_empty() {
            crate::service::RefreshMode::Forced {
                rejected_access_token: String::new(),
            }
        } else {
            crate::service::RefreshMode::Expired {
                lead_seconds: crate::service::CHAT_REFRESH_LEAD_SECONDS,
            }
        };
        let provider = stored_data(state, id)?
            .map(|(provider, _)| provider)
            .unwrap_or_default();
        // The error reaches the client: it carries the upstream status, never the endpoint body.
        let row = crate::service::refresh_oauth_connection(state, id, mode)
            .await
            .map_err(|error| {
                format!(
                    "agy-acp: refresh {role} token: {}",
                    crate::service::refresh_failure_message(&provider, &error)
                )
            })?;
        if let Some(row) = row {
            data = serde_json::from_str(&row.data)
                .map_err(|_| format!("agy-acp: decode connection data of {id}"))?;
            access = field(&data, "accessToken");
        }
    }
    if access.is_empty() {
        access = field(&data, "apiKey");
    }
    Ok(AcpCredentials {
        access_token: access,
        refresh_token: field(&data, "refreshToken"),
        expires_at: parse_expiry(&field(&data, "expiresAt")),
    })
}
