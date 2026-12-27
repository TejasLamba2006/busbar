use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::get};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tempfile::NamedTempFile;

const SUFFIX: &str = ".config.toml";
static MODEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*model\s*=\s*[\"']([^\"'\n]+)[\"']"#).expect("valid regex")
});
static FORBIDDEN_MODEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[\r\n\"]"#).expect("valid regex"));

#[derive(Serialize)]
struct Profile {
    name: String,
    model: String,
    command: String,
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
}

pub(super) fn routes() -> Router<crate::ApiState> {
    Router::new().route(
        "/api/cli-tools/codex-profiles",
        get(list).post(create).delete(remove),
    )
}

fn home() -> Result<PathBuf, ()> {
    crate::media::clientconfig::env::var("HOME")
        .or_else(|| crate::media::clientconfig::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .map(|path| path.join(".codex"))
        .ok_or(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && !name.eq_ignore_ascii_case("config")
}

fn profile_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{SUFFIX}"))
}

fn atomic_write(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing parent directory"))?;
    fs::create_dir_all(parent)?;
    let existing_mode = fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions());
    let mut temp = NamedTempFile::new_in(parent)?;
    use std::io::Write;
    temp.write_all(data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file().set_permissions(fs::Permissions::from_mode(
            existing_mode.map(|p| p.mode() & 0o777).unwrap_or(mode),
        ))?;
    }
    #[cfg(not(unix))]
    let _ = (existing_mode, mode);
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn error(status: StatusCode, message: &str) -> axum::response::Response {
    (status, Json(json!({"error": message}))).into_response()
}

async fn list() -> axum::response::Response {
    let Ok(dir) = home() else {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to resolve the home directory",
        );
    };
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(io_error) if io_error.kind() == std::io::ErrorKind::NotFound => {
            return Json(json!({"profiles": []})).into_response();
        }
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read profiles"),
    };
    let mut profiles = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().is_ok_and(|kind| kind.is_file())
            && name.ends_with(SUFFIX)
            && name != format!("config{SUFFIX}")
        {
            let name = name.trim_end_matches(SUFFIX).to_owned();
            let model = fs::read(profile_path(&dir, &name))
                .ok()
                .and_then(|bytes| {
                    let text = std::str::from_utf8(&bytes).ok()?.to_owned();
                    MODEL
                        .captures(&text)
                        .and_then(|capture| capture.get(1).map(|m| m.as_str().to_owned()))
                })
                .unwrap_or_default();
            profiles.push(Profile {
                command: format!("codex -p {name}"),
                name,
                model,
            });
        }
    }
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    Json(json!({"profiles": profiles})).into_response()
}

async fn create(body: axum::body::Bytes) -> axum::response::Response {
    let Ok(req) = serde_json::from_slice::<Request>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let name = req.name.trim().to_lowercase();
    if !valid_name(&name) {
        return error(
            StatusCode::BAD_REQUEST,
            "Profile name can only contain alphanumeric characters, dashes, underscores and cannot be 'config'",
        );
    }
    let model = req.model.trim();
    if model.is_empty() || model.len() > 256 || FORBIDDEN_MODEL.is_match(model) {
        return error(StatusCode::BAD_REQUEST, "Invalid model name");
    }
    let Ok(dir) = home() else {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to resolve the home directory",
        );
    };
    let content = format!("# codex -p {name}\nmodel = \"{model}\"\nmodel_provider = \"9router\"\n");
    if atomic_write(&profile_path(&dir, &name), content.as_bytes(), 0o600).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to save profile");
    }
    Json(json!({"success": true, "profile": Profile { name: name.clone(), model: model.to_owned(), command: format!("codex -p {name}") }})).into_response()
}

async fn remove(body: axum::body::Bytes) -> axum::response::Response {
    let Ok(req) = serde_json::from_slice::<Request>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let name = req.name.trim().to_lowercase();
    if !valid_name(&name) {
        return error(StatusCode::BAD_REQUEST, "Invalid profile name");
    }
    let Ok(dir) = home() else {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to resolve the home directory",
        );
    };
    match fs::remove_file(profile_path(&dir, &name)) {
        Ok(()) => Json(json!({"success": true, "message": format!("Profile {name} deleted")}))
            .into_response(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            error(StatusCode::NOT_FOUND, "Profile not found")
        }
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to delete profile",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_names_and_models_reject_path_and_toml_injection() {
        assert!(valid_name("Fast_profile-1"));
        assert!(!valid_name("../outside"));
        assert!(!valid_name("CONFIG"));
        assert!(FORBIDDEN_MODEL.is_match("model\"\nprovider = \"evil"));
        assert!(!FORBIDDEN_MODEL.is_match("provider/model-v2"));
    }

    #[test]
    fn profile_model_reader_handles_both_quote_styles() {
        for (raw, expected) in [("model = \"fast\"", "fast"), ("  model = 'slow'", "slow")] {
            assert_eq!(
                MODEL
                    .captures(raw)
                    .and_then(|caps| caps.get(1))
                    .map(|m| m.as_str()),
                Some(expected)
            );
        }
    }
}
#[cfg(test)]
#[path = "tools_codex_ports.rs"]
mod ports;
