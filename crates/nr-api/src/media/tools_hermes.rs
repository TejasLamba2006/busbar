#[path = "tools_hermes_yaml.rs"]
pub(super) mod yaml;
use axum::{
    Json, Router, body::Bytes, extract::Query, http::StatusCode, response::IntoResponse,
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
const IDENTITY: &[&str] = &[
    "config.yaml",
    ".env",
    "SOUL.md",
    "profile.yaml",
    "auth.json",
    "state.db",
];
#[derive(Clone)]
struct Home {
    name: String,
    dir: PathBuf,
    is_default: bool,
}
impl Home {
    fn config(&self) -> PathBuf {
        self.dir.join("config.yaml")
    }
    fn env(&self) -> PathBuf {
        self.dir.join(".env")
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    name: String,
    dir: String,
    is_default: bool,
    display_name: Option<String>,
    command: String,
    alias: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    has9_router: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    role: String,
    model: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Apply {
    profile: Option<String>,
    base_url: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    selections: Vec<Selection>,
    #[serde(default)]
    apply_to_all: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileQuery {
    profile: Option<String>,
    apply_to_all: Option<String>,
}
pub(super) fn routes() -> Router<crate::ApiState> {
    Router::new()
        .route("/api/cli-tools/hermes-profiles", get(profiles))
        .route(
            "/api/cli-tools/hermes-settings",
            get(settings).post(apply).delete(reset),
        )
}
fn root() -> PathBuf {
    crate::media::clientconfig::env::var("HERMES_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            crate::media::clientconfig::env::var("HOME")
                .or_else(|| crate::media::clientconfig::env::var("USERPROFILE"))
                .map(PathBuf::from)
                .map(|p| p.join(".hermes"))
        })
        .unwrap_or_else(|| PathBuf::from(".hermes"))
}
fn valid_name(name: &str) -> bool {
    !name.eq_ignore_ascii_case("default")
        && !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
fn resolve(name: &str) -> Result<Home, (&'static str, StatusCode)> {
    let name = name.trim();
    let base = root();
    if name.is_empty() || name == "default" {
        return Ok(Home {
            name: "default".into(),
            dir: base,
            is_default: true,
        });
    }
    if !valid_name(name) {
        return Err((
            "invalid Hermes profile name (letters, digits, - and _ only, max 64 chars)",
            StatusCode::BAD_REQUEST,
        ));
    }
    let root = base.join("profiles");
    let dir = root.join(name);
    if !dir.starts_with(&root) {
        return Err(("invalid Hermes profile path", StatusCode::BAD_REQUEST));
    }
    Ok(Home {
        name: name.into(),
        dir,
        is_default: false,
    })
}
fn read(path: &Path) -> Result<String, std::io::Error> {
    match fs::read_to_string(path) {
        Ok(data) => Ok(data),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}
fn atomic(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing parent"))?;
    fs::create_dir_all(parent)?;
    let permissions = fs::metadata(path).ok().map(|m| m.permissions());
    let mut temp = NamedTempFile::new_in(parent)?;
    use std::io::Write;
    temp.write_all(data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file().set_permissions(fs::Permissions::from_mode(
            permissions.map(|p| p.mode() & 0o777).unwrap_or(mode),
        ))?;
    }
    #[cfg(not(unix))]
    let _ = (permissions, mode);
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
fn local(provider: Option<&str>, base: Option<&str>) -> bool {
    yaml::is_local_config(provider, base)
}
fn profile(home: &Home) -> Result<Profile, std::io::Error> {
    let text = read(&home.config())?;
    let model = yaml::parse_model(&text);
    let base_url = model.as_ref().and_then(|b| b.base_url.clone());
    let model_name = model.as_ref().and_then(|b| b.default.clone());
    let delegation = yaml::parse_delegation(&text);
    let has = model
        .as_ref()
        .is_some_and(|b| local(b.provider.as_deref(), b.base_url.as_deref()))
        || delegation
            .as_ref()
            .is_some_and(|b| local(b.provider.as_deref(), b.base_url.as_deref()))
        || yaml::parse_auxiliary(&text)
            .iter()
            .any(|(_, b)| local(b.provider.as_deref(), b.base_url.as_deref()));
    Ok(Profile {
        name: home.name.clone(),
        dir: home.dir.to_string_lossy().into_owned(),
        is_default: home.is_default,
        display_name: read(&home.dir.join("profile.yaml"))
            .ok()
            .and_then(|v| yaml::display_name(&v)),
        command: if home.is_default {
            "hermes".into()
        } else {
            format!("hermes -p {}", home.name)
        },
        alias: (!home.is_default).then(|| home.name.clone()),
        model: model_name,
        base_url,
        has9_router: has,
    })
}
/// Whether the model, delegation or any auxiliary block points at a local 9router endpoint.
pub(super) fn text_has9router(text: &str) -> bool {
    yaml::parse_model(text).is_some_and(|b| local(b.provider.as_deref(), b.base_url.as_deref()))
        || yaml::parse_delegation(text)
            .is_some_and(|b| local(b.provider.as_deref(), b.base_url.as_deref()))
        || yaml::parse_auxiliary(text)
            .iter()
            .any(|(_, b)| local(b.provider.as_deref(), b.base_url.as_deref()))
}
/// `has9Router` of the default Hermes home.
pub(super) fn default_home_has9router() -> bool {
    read(&root().join("config.yaml")).is_ok_and(|text| !text.is_empty() && text_has9router(&text))
}
/// Sorted names of the valid profile directories under `profiles_root`; a
/// missing root has none.
pub(super) fn profile_dir_names(profiles_root: &Path) -> Vec<String> {
    scan_profile_dirs(profiles_root).unwrap_or_default()
}
fn scan_profile_dirs(profiles_root: &Path) -> std::io::Result<Vec<String>> {
    let dirs = match fs::read_dir(profiles_root) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut names = dirs
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| valid_name(n))
        .collect::<Vec<_>>();
    names.sort();
    Ok(names)
}
fn list() -> Result<Vec<Profile>, std::io::Error> {
    let default = resolve("").map_err(|_| std::io::Error::other("invalid default home"))?;
    let mut entries = vec![profile(&default)?];
    for name in scan_profile_dirs(&root().join("profiles"))? {
        let Ok(home) = resolve(&name) else { continue };
        if IDENTITY.iter().any(|item| home.dir.join(item).exists())
            && let Ok(entry) = profile(&home)
        {
            entries.push(entry)
        }
    }
    Ok(entries)
}
fn error(status: StatusCode, message: &str) -> axum::response::Response {
    (status, Json(json!({"error":message}))).into_response()
}
async fn profiles() -> axum::response::Response {
    match list() {
        Ok(profiles) => Json(json!({"profiles":profiles})).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to list hermes profiles",
        ),
    }
}
fn resolve_response(name: Option<&str>) -> Result<Home, axum::response::Response> {
    let home = resolve(name.unwrap_or("")).map_err(|(msg, code)| error(code, msg))?;
    if !home.is_default && !home.dir.is_dir() {
        return Err(error(
            StatusCode::NOT_FOUND,
            &format!("Hermes profile {:?} not found", home.name),
        ));
    }
    Ok(home)
}
async fn settings(Query(query): Query<ProfileQuery>) -> axum::response::Response {
    let home = match resolve_response(query.profile.as_deref()) {
        Ok(h) => h,
        Err(r) => return r,
    };
    let installed = std::env::var_os("PATH")
        .is_some_and(|p| {
            std::env::split_paths(&p)
                .any(|d| nr_core::platform::executable_in(&d, "hermes").is_some())
        })
        || home.config().exists();
    if !installed {
        return Json(
            json!({"installed":false,"settings":null,"message":"Hermes Agent is not installed"}),
        )
        .into_response();
    }
    let text = match read(&home.config()) {
        Ok(t) => t,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to check hermes settings",
            );
        }
    };
    let model = yaml::parse_model(&text);
    let delegation = yaml::parse_delegation(&text);
    let auxiliary = yaml::parse_auxiliary(&text);
    let has = model
        .as_ref()
        .is_some_and(|b| local(b.provider.as_deref(), b.base_url.as_deref()))
        || delegation
            .as_ref()
            .is_some_and(|b| local(b.provider.as_deref(), b.base_url.as_deref()))
        || auxiliary
            .iter()
            .any(|(_, b)| local(b.provider.as_deref(), b.base_url.as_deref()));
    let auxiliary = auxiliary
        .into_iter()
        .map(|(r, b)| (r, serde_json::to_value(b).unwrap_or(Value::Null)))
        .collect::<serde_json::Map<_, _>>();
    Json(json!({"installed":true,"profile":profile(&home).ok(),"settings":{"model":model,"delegation":delegation,"auxiliary":auxiliary},"has9Router":has,"configPath":home.config()})).into_response()
}
fn selections(req: &Apply) -> Vec<Selection> {
    let mut out = req
        .selections
        .iter()
        .filter(|s| !s.role.is_empty() && !s.model.trim().is_empty())
        .map(|s| Selection {
            role: s.role.clone(),
            model: s.model.trim().into(),
        })
        .collect::<Vec<_>>();
    if !out.iter().any(|s| s.role == "default") && !req.model.trim().is_empty() {
        out.push(Selection {
            role: "default".into(),
            model: req.model.trim().into(),
        })
    }
    out
}
fn write_settings(home: &Home, text: &str, key: &str) -> std::io::Result<()> {
    if home.is_default {
        fs::create_dir_all(&home.dir)?
    }
    atomic(&home.config(), text.as_bytes(), 0o644)?;
    if key.trim().is_empty() {
        return Ok(());
    }
    let env = yaml::upsert_env(&read(&home.env())?, "OPENAI_API_KEY", key);
    atomic(&home.env(), env.as_bytes(), 0o600)
}
async fn apply(Query(query): Query<ProfileQuery>, body: Bytes) -> axum::response::Response {
    let Ok(req) = serde_json::from_slice::<Apply>(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request body");
    };
    let selections = selections(&req);
    let mut base = req.base_url.trim().trim_end_matches('/').to_owned();
    if base.is_empty() || selections.is_empty() {
        return error(StatusCode::BAD_REQUEST, "baseUrl and model are required");
    }
    if !base.ends_with("/v1") {
        base.push_str("/v1")
    }
    if req.apply_to_all == Value::Bool(true)
        || req.apply_to_all == Value::String("true".into())
        || req.apply_to_all == Value::String("1".into())
        || query
            .apply_to_all
            .as_deref()
            .is_some_and(|v| v == "true" || v == "1")
    {
        return apply_all(
            &base,
            &req.api_key,
            selections
                .iter()
                .find(|s| s.role == "default")
                .map(|s| s.model.as_str())
                .unwrap_or(""),
        );
    }
    let home = match resolve_response(req.profile.as_deref()) {
        Ok(h) => h,
        Err(r) => return r,
    };
    let mut text = match read(&home.config()) {
        Ok(t) => t,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update hermes settings",
            );
        }
    };
    for s in selections {
        text = yaml::upsert_selection(&text, &s.role, &s.model, &base)
    }
    if write_settings(&home, &text, &req.api_key).is_err() {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update hermes settings",
        );
    }
    let message = if home.is_default {
        "Hermes settings applied successfully!".into()
    } else {
        format!("Hermes settings applied to profile {:?}!", home.name)
    };
    Json(json!({"success":true,"message":message,"profile":profile(&home).ok(),"configPath":home.config()})).into_response()
}
fn apply_all(base: &str, key: &str, model: &str) -> axum::response::Response {
    let profiles = match list() {
        Ok(p) => p,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update hermes settings",
            );
        }
    };
    let mut results = Vec::with_capacity(profiles.len());
    let mut updated = 0;
    for p in profiles {
        let result = apply_one(&p.name, base, key, model);
        if result["status"] == "updated" {
            updated += 1
        }
        results.push(result)
    }
    let skipped = results.len() - updated;
    Json(json!({"success":updated>0,"bulk":true,"results":results,"updated":updated,"skipped":skipped,"message":format!("Updated endpoint on {updated} profile(s)")})).into_response()
}
fn apply_one(name: &str, base: &str, key: &str, model: &str) -> Value {
    let home = match resolve(name) {
        Ok(h) => h,
        Err((reason, _)) => return json!({"profile":name,"status":"failed","reason":reason}),
    };
    let mut text = match read(&home.config()) {
        Ok(t) => t,
        Err(e) => return json!({"profile":name,"status":"failed","reason":e.to_string()}),
    };
    let main = yaml::parse_model(&text);
    if let Some(block) = main
        .as_ref()
        .filter(|b| b.default.is_some() && yaml::is_custom(b.provider.as_deref()))
    {
        let current = block.default.as_deref().unwrap_or_default().to_owned();
        text = yaml::upsert_model(&text, &yaml::build_model(&current, base));
        text = yaml::refresh_custom(&text, base);
        return match write_settings(&home, &text, key) {
            Ok(()) => json!({"profile":name,"status":"updated","model":current}),
            Err(e) => json!({"profile":name,"status":"failed","reason":e.to_string()}),
        };
    }
    if let Some(block) = main.filter(|b| b.default.is_some()) {
        return json!({"profile":name,"status":"skipped","reason":format!("main model uses provider {:?} — configure this profile individually",block.provider.unwrap_or_else(||"unknown".into()))});
    }
    if !model.is_empty() {
        text = yaml::upsert_model(&text, &yaml::build_model(model, base));
        return match write_settings(&home, &text, key) {
            Ok(()) => json!({"profile":name,"status":"updated","model":model}),
            Err(e) => json!({"profile":name,"status":"failed","reason":e.to_string()}),
        };
    }
    json!({"profile":name,"status":"skipped","reason":"no main model configured"})
}
async fn reset(Query(query): Query<ProfileQuery>, body: Bytes) -> axum::response::Response {
    let profile = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("profile").and_then(Value::as_str).map(str::to_owned));
    let home = match resolve_response(profile.as_deref().or(query.profile.as_deref())) {
        Ok(h) => h,
        Err(r) => return r,
    };
    let text = match fs::read_to_string(home.config()) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Json(
                json!({"success":true,"profile":home.name,"message":"No config file to reset"}),
            )
            .into_response();
        }
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to reset hermes settings",
            );
        }
    };
    let mut rest = text;
    let mut removed = json!({"model":false,"delegation":false,"auxiliary":[]});
    let mut kept: Vec<String> = Vec::new();
    if let Some(b) = yaml::parse_model(&rest) {
        if yaml::is_custom(b.provider.as_deref()) {
            rest = yaml::remove_model(&rest);
            removed["model"] = json!(true)
        } else {
            kept.push("model".to_owned())
        }
    }
    if let Some(b) = yaml::parse_delegation(&rest) {
        if yaml::is_custom(b.provider.as_deref()) {
            rest = yaml::remove_delegation(&rest);
            removed["delegation"] = json!(true)
        } else {
            kept.push("delegation".to_owned())
        }
    }
    let mut roles = yaml::parse_auxiliary(&rest);
    roles.sort_by(|a, b| a.0.cmp(&b.0));
    let mut deleted = Vec::new();
    for (role, b) in roles {
        if yaml::is_custom(b.provider.as_deref()) {
            rest = yaml::remove_auxiliary(&rest, &role);
            deleted.push(role)
        } else {
            kept.push(role);
        }
    }
    removed["auxiliary"] = json!(deleted);
    if write_settings(&home, rest.trim_start_matches('\n'), "").is_err() {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset hermes settings",
        );
    }
    Json(json!({"success":true,"profile":home.name,"removed":removed,"kept":kept,"message":format!("9router model blocks removed{}",if home.is_default{String::new()}else{format!(" in profile {:?}",home.name)})})).into_response()
}
#[cfg(test)]
#[path = "tools_hermes_ports.rs"]
mod ports;
