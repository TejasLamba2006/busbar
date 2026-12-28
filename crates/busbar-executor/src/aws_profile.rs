//! Default profile loader for the AWS resolver: the Rust stand-in for the Go AWS SDK's
//! shared-config provider chain. Handles static keys in `~/.aws/credentials`,
//! `credential_process`, IAM Identity Center (SSO) profiles via the CLI token cache, and
//! `role_arn` + `source_profile` role assumption through STS.
//! Not covered (the SDK's remaining sources): web identity, IMDS/ECS and MFA prompts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::aws::{Credentials, SignOptions, sign_request};

type Loaded = Result<(Credentials, Option<DateTime<Utc>>), String>;
type Section = HashMap<String, String>;

const MAX_CHAIN_DEPTH: usize = 5;

#[derive(Debug, Clone)]
pub(crate) struct AwsFiles {
    pub config: PathBuf,
    pub credentials: PathBuf,
    pub sso_cache: PathBuf,
}

impl AwsFiles {
    fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        let aws = home.join(".aws");
        let path_env =
            |key: &str, fallback: PathBuf| std::env::var_os(key).map_or(fallback, PathBuf::from);
        Self {
            config: path_env("AWS_CONFIG_FILE", aws.join("config")),
            credentials: path_env("AWS_SHARED_CREDENTIALS_FILE", aws.join("credentials")),
            sso_cache: aws.join("sso").join("cache"),
        }
    }
}

pub(crate) async fn load_profile(profile: String) -> Loaded {
    load_profile_from(&AwsFiles::from_env(), &profile, 0).await
}

/// Parses an AWS ini file into sections; `[profile x]` is normalised to `x` when
/// `strip_profile_prefix` is set (the config file's naming).
fn parse_ini(text: &str, strip_profile_prefix: bool) -> HashMap<String, Section> {
    let mut sections: HashMap<String, Section> = HashMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let name = name.trim();
            let name = if strip_profile_prefix {
                name.strip_prefix("profile ").map_or(name, str::trim)
            } else {
                name
            };
            sections.entry(name.to_owned()).or_default();
            current = Some(name.to_owned());
        } else if let (Some(section), Some((key, value))) = (&current, line.split_once('=')) {
            sections
                .entry(section.clone())
                .or_default()
                .insert(key.trim().to_lowercase(), value.trim().to_owned());
        }
    }
    sections
}

async fn read_optional(path: &Path) -> String {
    tokio::fs::read_to_string(path).await.unwrap_or_default()
}

async fn load_profile_from(files: &AwsFiles, profile: &str, depth: usize) -> Loaded {
    if depth > MAX_CHAIN_DEPTH {
        return Err("source_profile chain is too deep or cyclic".into());
    }
    let config = parse_ini(&read_optional(&files.config).await, true);
    let credentials = parse_ini(&read_optional(&files.credentials).await, false);
    let mut props = config.get(profile).cloned().unwrap_or_default();
    // The credentials file wins for the keys it carries, as in the SDK.
    props.extend(credentials.get(profile).cloned().unwrap_or_default());
    if props.is_empty() {
        return Err(format!(
            "profile {profile:?} was not found in the AWS config or credentials files"
        ));
    }

    if let (Some(role), Some(source)) = (props.get("role_arn"), props.get("source_profile")) {
        let (source_credentials, _) = Box::pin(load_profile_from(files, source, depth + 1)).await?;
        return assume_role(&props, role, source_credentials).await;
    }
    if let (Some(key), Some(secret)) = (
        props.get("aws_access_key_id"),
        props.get("aws_secret_access_key"),
    ) {
        return Ok((
            Credentials {
                access_key_id: key.clone(),
                secret_access_key: secret.clone(),
                session_token: props.get("aws_session_token").cloned().unwrap_or_default(),
            },
            None,
        ));
    }
    if let Some(command) = props.get("credential_process") {
        return credential_process(command).await;
    }
    if props.contains_key("sso_session") || props.contains_key("sso_start_url") {
        return sso_credentials(files, &props, &config).await;
    }
    Err(format!(
        "profile {profile:?} has no credential source this gateway can resolve"
    ))
}

/// Splits a command line the way the SDK does: whitespace separated, double/single quotes
/// group words, no shell involved.
fn split_command(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for ch in command.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quote = Some(ch);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (None, c) => current.push(c),
        }
    }
    if started || !current.is_empty() {
        words.push(current);
    }
    words
}

async fn credential_process(command: &str) -> Loaded {
    let words = split_command(command);
    let (program, args) = words.split_first().ok_or("credential_process is empty")?;
    let output = tokio::process::Command::new(program)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("credential_process failed to start: {error}"))?;
    if !output.status.success() {
        return Err(format!("credential_process exited with {}", output.status));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("credential_process output is not JSON: {error}"))?;
    if value["Version"].as_i64() != Some(1) {
        return Err("credential_process output must carry \"Version\": 1".into());
    }
    let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
    let expiry = value["Expiration"]
        .as_str()
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|time| time.with_timezone(&Utc));
    Ok((
        Credentials {
            access_key_id: text("AccessKeyId"),
            secret_access_key: text("SecretAccessKey"),
            session_token: text("SessionToken"),
        },
        expiry,
    ))
}

async fn sso_credentials(
    files: &AwsFiles,
    props: &Section,
    config: &HashMap<String, Section>,
) -> Loaded {
    let (start_url, region, cache_key) = if let Some(session) = props.get("sso_session") {
        let section = config
            .get(&format!("sso-session {session}"))
            .or_else(|| config.get(session))
            .ok_or_else(|| format!("sso-session {session:?} is not defined in the AWS config"))?;
        (
            section.get("sso_start_url").cloned().unwrap_or_default(),
            section.get("sso_region").cloned().unwrap_or_default(),
            session.clone(),
        )
    } else {
        let start = props.get("sso_start_url").cloned().unwrap_or_default();
        (
            start.clone(),
            props.get("sso_region").cloned().unwrap_or_default(),
            start,
        )
    };
    let account = props
        .get("sso_account_id")
        .ok_or("sso_account_id is missing")?;
    let role = props
        .get("sso_role_name")
        .ok_or("sso_role_name is missing")?;
    if start_url.is_empty() || region.is_empty() {
        return Err("sso_start_url and sso_region are required".into());
    }

    let token_path = files.sso_cache.join(format!(
        "{}.json",
        hex::encode(Sha1::digest(cache_key.as_bytes()))
    ));
    let raw = tokio::fs::read_to_string(&token_path)
        .await
        .map_err(|_| "no cached SSO token; the SSO session is missing or expired".to_owned())?;
    let token: Value = serde_json::from_str(&raw)
        .map_err(|error| format!("SSO token cache is unreadable: {error}"))?;
    let access_token = token["accessToken"]
        .as_str()
        .ok_or("SSO token cache has no accessToken")?;
    let expired = token["expiresAt"]
        .as_str()
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .is_none_or(|time| time <= Utc::now());
    if expired {
        return Err("the cached SSO token has expired".into());
    }

    let base = std::env::var("AWS_ENDPOINT_URL_SSO")
        .unwrap_or_else(|_| format!("https://portal.sso.{region}.amazonaws.com"));
    let url = format!(
        "{}/federation/credentials?account_id={}&role_name={}",
        base.trim_end_matches('/'),
        urlencoding::encode(account),
        urlencoding::encode(role)
    );
    let response = http_client()?
        .get(url)
        .header("x-amz-sso_bearer_token", access_token)
        .send()
        .await
        .map_err(|error| format!("SSO GetRoleCredentials failed: {error}"))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!("SSO GetRoleCredentials returned HTTP {status}"));
    }
    let role_credentials = &body["roleCredentials"];
    let text = |key: &str| {
        role_credentials[key]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let expiry = role_credentials["expiration"]
        .as_i64()
        .and_then(DateTime::from_timestamp_millis);
    Ok((
        Credentials {
            access_key_id: text("accessKeyId"),
            secret_access_key: text("secretAccessKey"),
            session_token: text("sessionToken"),
        },
        expiry,
    ))
}

async fn assume_role(props: &Section, role_arn: &str, source: Credentials) -> Loaded {
    if props.contains_key("mfa_serial") {
        return Err("profiles that require an MFA code are not supported".into());
    }
    let region = props.get("region").map_or("us-east-1", String::as_str);
    let base = std::env::var("AWS_ENDPOINT_URL_STS")
        .unwrap_or_else(|_| format!("https://sts.{region}.amazonaws.com"));
    let session_name = props
        .get("role_session_name")
        .cloned()
        .unwrap_or_else(|| format!("busbar-{}", Utc::now().timestamp()));
    let mut form = format!(
        "Action=AssumeRole&Version=2011-06-15&RoleArn={}&RoleSessionName={}",
        urlencoding::encode(role_arn),
        urlencoding::encode(&session_name)
    );
    if let Some(external) = props.get("external_id") {
        form.push_str(&format!("&ExternalId={}", urlencoding::encode(external)));
    }
    if let Some(duration) = props.get("duration_seconds") {
        form.push_str(&format!(
            "&DurationSeconds={}",
            urlencoding::encode(duration)
        ));
    }
    let url = format!("{}/", base.trim_end_matches('/'));
    let signed = sign_request(&SignOptions {
        method: "POST".into(),
        url: url.clone(),
        headers: [
            (
                "Content-Type".to_owned(),
                "application/x-www-form-urlencoded; charset=utf-8".to_owned(),
            ),
            ("Accept".to_owned(), "application/json".to_owned()),
        ]
        .into(),
        body: form.clone().into_bytes(),
        region: region.to_owned(),
        service: "sts".into(),
        credentials: source,
        single_encode_path: false,
    })
    .map_err(|error| error.0)?;
    let mut request = http_client()?.post(url);
    for (name, value) in signed {
        // host is derived by the transport; sending our own copy would duplicate it.
        if !name.eq_ignore_ascii_case("host") {
            request = request.header(name, value);
        }
    }
    let response = request
        .body(form)
        .send()
        .await
        .map_err(|error| format!("STS AssumeRole failed: {error}"))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!("STS AssumeRole returned HTTP {status}"));
    }
    let credentials = &body["AssumeRoleResponse"]["AssumeRoleResult"]["Credentials"];
    let text = |key: &str| credentials[key].as_str().unwrap_or_default().to_owned();
    #[allow(clippy::cast_possible_truncation)]
    let expiry = credentials["Expiration"]
        .as_f64()
        .and_then(|seconds| DateTime::from_timestamp_millis((seconds * 1000.0) as i64));
    Ok((
        Credentials {
            access_key_id: text("AccessKeyId"),
            secret_access_key: text("SecretAccessKey"),
            session_token: text("SessionToken"),
        },
        expiry,
    ))
}

fn http_client() -> Result<reqwest::Client, String> {
    // SSO and STS calls are part of serving a request, so they follow the global proxy setting.
    crate::egress::with_outbound_proxy(reqwest::Client::builder())
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path) -> AwsFiles {
        AwsFiles {
            config: dir.join("config"),
            credentials: dir.join("credentials"),
            sso_cache: dir.join("sso"),
        }
    }

    #[test]
    fn split_command_groups_quotes() {
        assert_eq!(
            split_command(r#"cmd --a "b c" 'd e' f"#),
            ["cmd", "--a", "b c", "d e", "f"]
        );
    }

    #[tokio::test]
    async fn static_keys_come_from_the_credentials_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("credentials"),
            "[prod]\naws_access_key_id = AKIAPROD\naws_secret_access_key = s3cret\naws_session_token = tok\n",
        )
        .unwrap();
        let (credentials, expiry) = load_profile_from(&files(dir.path()), "prod", 0)
            .await
            .unwrap();
        assert_eq!(credentials.access_key_id, "AKIAPROD");
        assert_eq!(credentials.session_token, "tok");
        assert!(expiry.is_none());
        let error = load_profile_from(&files(dir.path()), "missing", 0)
            .await
            .unwrap_err();
        assert!(error.contains("was not found"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn credential_process_output_is_parsed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("creds.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"Version\":1,\"AccessKeyId\":\"AKIAPROC\",\"SecretAccessKey\":\"sec\",\"SessionToken\":\"tok\",\"Expiration\":\"2099-01-01T00:00:00Z\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            dir.path().join("config"),
            format!(
                "[profile proc]\ncredential_process = {}\n",
                script.display()
            ),
        )
        .unwrap();
        let (credentials, expiry) = load_profile_from(&files(dir.path()), "proc", 0)
            .await
            .unwrap();
        assert_eq!(credentials.access_key_id, "AKIAPROC");
        assert_eq!(expiry.unwrap().to_rfc3339(), "2099-01-01T00:00:00+00:00");
    }

    #[tokio::test]
    async fn expired_sso_token_names_the_fix_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config"),
            "[profile sso]\nsso_start_url = https://x.awsapps.com/start\nsso_region = us-east-1\nsso_account_id = 1\nsso_role_name = r\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("sso")).unwrap();
        let name = hex::encode(Sha1::digest(b"https://x.awsapps.com/start"));
        std::fs::write(
            dir.path().join("sso").join(format!("{name}.json")),
            r#"{"accessToken":"t","expiresAt":"2000-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        let error = load_profile_from(&files(dir.path()), "sso", 0)
            .await
            .unwrap_err();
        assert!(error.contains("expired"), "{error}");
    }

    /// SSO and STS calls leave through the global outbound proxy, not direct.
    #[tokio::test]
    async fn credential_calls_follow_the_global_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = proxy.local_addr().unwrap();
        let seen = tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut buffer = vec![0u8; 2048];
            let read = stream.read(&mut buffer).await.unwrap();
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}")
                .await;
            String::from_utf8_lossy(&buffer[..read]).into_owned()
        });
        // Local hosts stay out of the proxy, so tests that run beside this one are unaffected.
        let setting = serde_json::json!({
            "outboundProxyEnabled": true,
            "outboundProxyUrl": format!("http://{address}"),
            "outboundNoProxy": "127.0.0.1,localhost,provider.invalid",
        });
        busbar_core::outbound_proxy::apply_settings(setting.as_object().unwrap());
        let reply = http_client()
            .unwrap()
            .get("http://aws-credentials.invalid/federation")
            .send()
            .await;
        busbar_core::outbound_proxy::apply_settings(&serde_json::Map::new());
        reply.expect("the proxy answered");
        let request = seen.await.unwrap();
        assert!(
            request.starts_with("GET http://aws-credentials.invalid/federation"),
            "{request}"
        );
    }
}
