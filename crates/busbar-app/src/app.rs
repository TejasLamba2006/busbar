use std::{
    fs,
    net::{IpAddr, Ipv6Addr},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde_json::{Value, json};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(target_os = "linux")]
use crate::linux::{secret_delete, secret_get, secret_set};
#[cfg(target_os = "macos")]
use crate::macos::{secret_delete, secret_get, secret_set};
#[cfg(windows)]
use crate::windows::{secret_delete, secret_get, secret_set};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CloseAction {
    Tray,
    Minimize,
    Quit,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Open,
    SwitchServer,
    OnClose(CloseAction),
    Quit,
    QuitAndStop,
}

pub struct MenuItem {
    pub label: &'static str,
    pub command: Command,
    pub checked: bool,
}

pub enum Page {
    Url(String),
    Html(String),
}

pub enum Effect {
    None,
    Open,
    Load(Page),
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Settings {
    close_action: CloseAction,
    notice_shown: bool,
    server: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { close_action: CloseAction::Tray, notice_shown: false, server: None }
    }
}

impl Settings {
    fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .map(|value| Self {
                close_action: match value.get("closeAction").and_then(Value::as_str) {
                    Some("Minimize") => CloseAction::Minimize,
                    Some("Quit") => CloseAction::Quit,
                    _ => CloseAction::Tray,
                },
                notice_shown: value.get("noticeShown").and_then(Value::as_bool).unwrap_or(false),
                server: value.get("server").and_then(Value::as_str).and_then(|s| normalize_server(s).ok()),
            })
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().recursive(true).mode(0o700).create(parent).or_else(|error| {
                    if parent.is_dir() { Ok(()) } else { Err(error) }
                })?;
            }
            #[cfg(not(unix))]
            fs::create_dir_all(parent)?;
        }
        let contents = serde_json::to_vec(&json!({
            "closeAction": match self.close_action {
                CloseAction::Tray => "Tray",
                CloseAction::Minimize => "Minimize",
                CloseAction::Quit => "Quit",
            },
            "noticeShown": self.notice_shown,
            "server": self.server,
        }))
        .map_err(std::io::Error::other)?;
        fs::write(path, contents)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
}

pub struct App {
    state: Mutex<AppState>,
}

struct AppState {
    settings: Settings,
    settings_path: PathBuf,
    remote_mode: bool,
    local_server: Option<String>,
    local_port: Option<u16>,
    pending_password: Option<String>,
    saved_password_attempted: bool,
    remember_password: bool,
    /// Start on the connect page even when a server is saved.
    choose_server: bool,
}

impl App {
    pub fn new(remote_mode: bool, initial_url: Option<&str>) -> Self {
        Self::with_settings_path(remote_mode, initial_url, data_dir().join("settings.json"))
    }

    fn with_settings_path(remote_mode: bool, initial_url: Option<&str>, settings_path: PathBuf) -> Self {
        let mut settings = Settings::load(&settings_path);
        let initial_server = initial_url.and_then(|raw| normalize_server(raw).ok());
        let local_server = (!remote_mode).then(|| initial_server.clone()).flatten();
        if remote_mode && let Some(server) = initial_server {
            settings.server = Some(server);
            let _ = settings.save(&settings_path);
        }
        let local_port = local_server.as_deref().and_then(server_port);
        Self {
            state: Mutex::new(AppState {
                settings,
                settings_path,
                remote_mode,
                local_server,
                local_port,
                pending_password: None,
                saved_password_attempted: false,
                remember_password: false,
                choose_server: false,
            }),
        }
    }

    /// Goes to the connect page with the saved address filled in. Nothing saved is forgotten.
    pub fn choose_server(&self) -> Effect {
        let mut state = self.state.lock().expect("app state poisoned");
        state.remote_mode = true;
        state.local_server = None;
        state.choose_server = true;
        drop(state);
        Effect::Load(self.start_page())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn is_choosing_server(&self) -> bool {
        self.state.lock().expect("app state poisoned").choose_server
    }

    #[cfg(target_os = "linux")]
    pub fn is_remote(&self) -> bool {
        self.state.lock().expect("app state poisoned").remote_mode
    }

    pub fn start_page(&self) -> Page {
        let state = self.state.lock().expect("app state poisoned");
        if state.choose_server {
            Page::Html(connect_page_with_server(state.settings.server.as_deref().unwrap_or_default(), ""))
        } else if let Some(server) = state.local_server.as_ref() {
            Page::Url(server.clone())
        } else if state.remote_mode {
            if let Some(server) = state.settings.server.as_ref() {
                Page::Url(server.clone())
            } else {
                Page::Html(connect_page())
            }
        } else {
            Page::Html(connect_page())
        }
    }

    pub fn close_action(&self) -> CloseAction {
        self.state.lock().expect("app state poisoned").settings.close_action
    }

    pub fn first_hide_notice(&self) -> Option<&'static str> {
        let mut state = self.state.lock().expect("app state poisoned");
        if state.settings.notice_shown {
            return None;
        }
        state.settings.notice_shown = true;
        let _ = state.settings.save(&state.settings_path);
        Some("Busbar is still running in the tray.")
    }

    pub fn menu(&self) -> Vec<MenuItem> {
        let state = self.state.lock().expect("app state poisoned");
        let mut items = vec![MenuItem { label: "Open Busbar", command: Command::Open, checked: false }];
        for (label, action) in [
            ("When I close the window: keep running in the tray", CloseAction::Tray),
            ("When I close the window: minimise", CloseAction::Minimize),
            ("When I close the window: quit", CloseAction::Quit),
        ] {
            items.push(MenuItem { label, command: Command::OnClose(action), checked: state.settings.close_action == action });
        }
        if state.remote_mode {
            items.push(MenuItem { label: "Switch server", command: Command::SwitchServer, checked: false });
        }
        items.push(MenuItem { label: "Quit", command: Command::Quit, checked: false });
        if !state.remote_mode && state.local_server.is_some() {
            items.push(MenuItem { label: "Quit and stop the server", command: Command::QuitAndStop, checked: false });
        }
        items
    }

    pub fn handle(&self, command: Command) -> Effect {
        let mut state = self.state.lock().expect("app state poisoned");
        match command {
            Command::Open => Effect::Open,
            Command::OnClose(action) => {
                state.settings.close_action = action;
                let _ = state.settings.save(&state.settings_path);
                Effect::None
            }
            Command::SwitchServer => {
                if !state.remote_mode { return Effect::None; }
                if let Some(server) = state.local_server.take() {
                    secret_delete(&server);
                }
                if let Some(server) = state.settings.server.take() {
                    secret_delete(&server);
                }
                state.pending_password = None;
                let _ = state.settings.save(&state.settings_path);
                Effect::Load(Page::Html(connect_page()))
            }
            Command::Quit => Effect::Quit,
            Command::QuitAndStop => {
                if !state.remote_mode {
                    let executable = std::env::current_exe().ok().and_then(|path| {
                        let name = if cfg!(windows) { "busbar.exe" } else { "busbar" };
                        path.parent().map(|parent| parent.join(name))
                    });
                    if let Some(executable) = executable {
                        let mut command = std::process::Command::new(executable);
                        if let Some(port) = state.local_port { command.arg(format!("--port={port}")); }
                        command
                            .arg("stop")
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null());
                        #[cfg(windows)]
                        command.creation_flags(0x08000000);
                        let _ = command.spawn();
                    }
                }
                Effect::Quit
            }
        }
    }

    pub fn accepts_message_source(&self, source: &str) -> bool {
        let state = self.state.lock().expect("app state poisoned");
        if source == "about:blank" { return state.local_server.is_none() && (state.remote_mode || state.settings.server.is_none()); }
        state.remote_mode && state.settings.server.as_deref().is_some_and(|server| same_origin(source, server))
    }

    pub fn on_message(&self, raw: &str) -> Effect {
        let Ok(message) = serde_json::from_str::<Value>(raw) else { return Effect::None };
        if message.get("type").and_then(Value::as_str) == Some("login-result") || message.get("type").and_then(Value::as_str) == Some("busbarLoginResult") {
            let (Some(server), Some(status), Some(password)) = (
                message.get("server").and_then(Value::as_str),
                message.get("status").and_then(Value::as_u64),
                message.get("password").and_then(Value::as_str),
            ) else { return Effect::None };
            let error = message.get("error").and_then(Value::as_str);
            return self.on_login_result(server, status as u16, password, message.get("remember").and_then(Value::as_bool) == Some(true), error);
        }
        if message.get("type").and_then(Value::as_str) != Some("connect") { return Effect::None; }
        let Some(address) = message.get("server").and_then(Value::as_str) else { return Effect::None };
        let server = match normalize_server(address) {
            Ok(server) => server,
            Err(error) => return Effect::Load(Page::Html(connect_page_with_error(error))),
        };
        let insecure = is_public_http(&server);
        if insecure && message.get("allowInsecure").and_then(Value::as_bool) != Some(true) {
            return Effect::Load(Page::Html(connect_page_with_server_and_warning(address, "", true)));
        }
        let Some(password) = message.get("password").and_then(Value::as_str) else { return Effect::None };
        let remember = message.get("remember").and_then(Value::as_bool) == Some(true);
        if !remember { secret_delete(&server); }
        let mut state = self.state.lock().expect("app state poisoned");
        state.pending_password = Some(password.to_owned());
        state.saved_password_attempted = true;
        state.remember_password = remember;
        state.settings.server = Some(server.clone());
        let _ = state.settings.save(&state.settings_path);
        Effect::Load(Page::Url(server))
    }

    pub fn on_loaded(&self, loaded: &str) -> Option<String> {
        let mut state = self.state.lock().expect("app state poisoned");
        let server = state.settings.server.clone()?;
        if !same_origin(loaded, &server) { return None; }
        let (password, remember) = if let Some(password) = state.pending_password.take() {
            (password, state.remember_password)
        } else if state.remote_mode && !state.saved_password_attempted {
            state.saved_password_attempted = true;
            (secret_get(&server)?, true)
        } else {
            return None;
        };
        Some(login_script(&server, &password, remember))
    }

    pub fn on_login_result(&self, server: &str, status: u16, password: &str, remember: bool, error: Option<&str>) -> Effect {
        let mut state = self.state.lock().expect("app state poisoned");
        if !state.remote_mode || state.settings.server.as_deref() != Some(server) { return Effect::None; }
        if (200..300).contains(&status) {
            if remember && let Err(error) = secret_set(server, password) {
                return Effect::Load(Page::Html(connect_page_with_server(server, &format!("Could not save password: {error}"))));
            }
            state.pending_password = None;
            return Effect::None;
        }
        if status == 401 {
            secret_delete(server);
        }
        if status == 429 || status == 401 {
            let message = error.unwrap_or(if status == 429 { "Login is temporarily locked. Try again later." } else { "Invalid password." });
            return Effect::Load(Page::Html(connect_page_with_server(server, message)));
        }
        Effect::None
    }

    pub fn on_load_failed(&self, url: &str, reason: &str) -> Effect {
        let state = self.state.lock().expect("app state poisoned");
        if !state.remote_mode || !state.settings.server.as_deref().is_some_and(|server| same_origin(url, server)) {
            return Effect::None;
        }
        let server = state.settings.server.as_deref().unwrap_or(url);
        Effect::Load(Page::Html(connect_page_with_server_and_warning(server, reason, is_public_http(server))))
    }
}

fn data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(path) = std::env::var_os("APPDATA") { return PathBuf::from(path).join("Busbar"); }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::home_dir() { return home.join("Library/Application Support/Busbar"); }
    if let Some(path) = std::env::var_os("XDG_DATA_HOME") {
        let path = PathBuf::from(path);
        if path.is_absolute() { return path.join("busbar-app"); }
    }
    std::env::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".local/share/busbar-app")
}

fn normalize_server(input: &str) -> Result<String, &'static str> {
    let input = input.trim();
    if input.is_empty() || input.chars().any(char::is_control) { return Err("Enter a valid server address."); }
    let candidate = if input.contains("://") {
        input.to_owned()
    } else if let Ok(ip) = input.parse::<IpAddr>() {
        let scheme = if ip.is_loopback() || ip.private_or_local() { "http" } else { "https" };
        match ip {
            IpAddr::V4(ip) => format!("{scheme}://{ip}"),
            IpAddr::V6(ip) => format!("{scheme}://[{ip}]"),
        }
    } else {
        let authority = input.split(['/', '?', '#']).next().unwrap_or_default();
        let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
        let host = if host.starts_with('[') {
            host.split_once(']').map_or(host, |(host, _)| &host[1..])
        } else {
            host.split_once(':').map_or(host, |(host, _)| host)
        };
        let local = match host.parse::<IpAddr>() {
            Ok(ip) => ip.is_loopback() || ip.private_or_local(),
            Err(_) => host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost"),
        };
        format!("{}://{input}", if local { "http" } else { "https" })
    };
    let (scheme, rest) = candidate.split_once("://").ok_or("Use an http or https server address.")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err("Use an http or https server address.");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.contains('\\')
        || authority.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err("Server address cannot include credentials and must have a host.");
    }
    if let Some(stripped) = authority.strip_prefix('[') {
        let (ip, tail) = stripped.split_once(']').ok_or("Enter a valid server address.")?;
        ip.parse::<Ipv6Addr>().map_err(|_| "Enter a valid server address.")?;
        if !tail.is_empty() && (!tail.starts_with(':') || tail[1..].parse::<u16>().is_err() || tail[1..].parse::<u16>() == Ok(0)) {
            return Err("Enter a valid server address.");
        }
    } else {
        let (host, port) = authority.rsplit_once(':').filter(|(host, port)| !host.contains(':') && !port.is_empty())
            .map_or((authority, None), |(host, port)| (host, Some(port)));
        if port.is_some_and(|port| port.parse::<u16>().is_err() || port.parse::<u16>() == Ok(0)) || host.is_empty() || host.starts_with('.') || host.ends_with('.')
            || !host.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')) {
            return Err("Enter a valid server address.");
        }
    }
    Ok(format!("{}://{authority}", scheme.to_ascii_lowercase()))
}

trait LocalIp {
    fn private_or_local(self) -> bool;
}

impl LocalIp for IpAddr {
    fn private_or_local(self) -> bool {
        match self {
            IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified(),
            IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_unspecified(),
        }
    }
}

fn origin(raw: &str) -> Option<(String, String, u16)> {
    let normalized = normalize_server(raw).ok()?;
    let (scheme, rest) = normalized.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        let port = match authority[end + 1..].strip_prefix(':') {
            Some(port) => port.parse().ok()?,
            None => default_port,
        };
        (authority[1..end].to_ascii_lowercase(), port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host.to_ascii_lowercase(), port.parse().ok()?)
    } else {
        (authority.to_ascii_lowercase(), default_port)
    };
    let port = if port == 0 { default_port } else { port };
    Some((scheme.to_owned(), host, port))
}

fn server_port(raw: &str) -> Option<u16> {
    let authority = raw.split_once("://")?.1.split(['/', '?', '#']).next()?;
    if authority.starts_with('[') {
        authority.split_once(']')?.1.strip_prefix(':')?.parse().ok()
    } else {
        authority.rsplit_once(':').and_then(|(_, port)| port.parse().ok())
    }
}

fn same_origin(loaded: &str, server: &str) -> bool {
    origin(loaded) == origin(server)
}

fn is_public_http(server: &str) -> bool {
    if !server.starts_with("http://") { return false; }
    let authority = &server[7..];
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next().unwrap_or_default()
    } else {
        authority.rsplit_once(':').filter(|(host, _)| !host.contains(':')).map_or(authority, |(host, _)| host)
    };
    match host.parse::<IpAddr>() {
        Ok(ip) => !ip.private_or_local(),
        Err(_) => !host.eq_ignore_ascii_case("localhost") && !host.ends_with(".localhost"),
    }
}

fn login_script(server: &str, password: &str, remember: bool) -> String {
    let password = serde_json::to_string(password).expect("serializing a string cannot fail")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let server = serde_json::to_string(server).expect("serializing a string cannot fail")
        .replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
    let remember = if remember { "true" } else { "false" };
    format!(r#"(async()=>{{try{{const health=await fetch('/health',{{credentials:'same-origin'}});const api=health.ok?health:await fetch('/api/health',{{credentials:'same-origin'}});if(!api.ok)return;const status=await fetch('/api/auth/status',{{credentials:'same-origin'}});if(!status.ok)return;const auth=await status.json();if(typeof auth.requireLogin!=='boolean'||typeof auth.authenticated!=='boolean')return;if(!auth.requireLogin||auth.authenticated){{location.replace('/dashboard');return}}const result=await fetch('/api/auth/login',{{method:'POST',credentials:'same-origin',headers:{{'Content-Type':'application/json'}},body:JSON.stringify({{password:{password}}})}});const report=error=>window.busbarLoginResult?.({{server:{server},status:result.status,password:{password},remember:{remember},error}});if(result.ok){{report();sessionStorage.setItem('9router_auth','true');localStorage.setItem('9router_auth','true');location.replace('/dashboard');return}}let data={{}};try{{data=await result.json()}}catch{{}};const error=data.error?.message||data.error||data.message;const totp=data.totpRequired===true;if(!totp&&(result.status===401||result.status===429)){{report(error);return}}const url=new URL(location.href);url.pathname='/login';url.searchParams.set('error',String(error||'Sign-in failed.'));if(totp)url.searchParams.set('totpRequired','1');location.replace(url.href)}}catch{{}}}})();"#)
}

fn escape_html(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn connect_page() -> String { connect_page_with_server_and_warning("", "", false) }

fn connect_page_with_error(error: &str) -> String { connect_page_with_server_and_warning("", error, false) }

fn connect_page_with_server(server: &str, error: &str) -> String {
    connect_page_with_server_and_warning(server, error, false)
}

fn connect_page_with_server_and_warning(server: &str, error: &str, confirm_http: bool) -> String {
    let server = escape_html(server).replace('{', "&#123;").replace('}', "&#125;");
    let error = escape_html(error).replace('{', "&#123;").replace('}', "&#125;");
    let warning_hidden = if confirm_http { "" } else { "hidden" };
    format!(r##"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Connect to Busbar</title><style>
:root{{color-scheme:light dark;--bg:#f1f4f1;--surface:#fcfdfc;--text:#1a1e1b;--muted:#525b55;--border:#c5cec8;--field:#869089;--accent:#a83a0a;--accent-fill:#c4450f;--warning:#7a4e00;--error:#b4232f}}@media(prefers-color-scheme:dark){{:root{{--bg:#131614;--surface:#1b1f1c;--text:#e9edea;--muted:#a9b3ac;--border:#414a44;--field:#6b756e;--accent:#ff8a5c;--accent-fill:#c4450f;--warning:#e2ab4c;--error:#ff8a8f}}}}*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:var(--bg);color:var(--text);font:16px system-ui,sans-serif}}main{{width:min(100%,440px);background:var(--surface);border:1px solid var(--border);padding:32px}}.mark{{font-size:14px;font-weight:800;letter-spacing:.12em;color:var(--accent);margin-bottom:24px}}h1{{margin:0 0 8px;font-size:25px}}p{{color:var(--muted);line-height:1.5}}label{{display:block;margin:18px 0 7px;font-weight:600}}input[type=text],input[type=password]{{width:100%;padding:11px 12px;border:1px solid var(--field);border-radius:3px;background:var(--bg);color:var(--text);font:inherit}}.remember,.confirm{{display:flex;align-items:flex-start;gap:9px;font-size:14px;font-weight:400;line-height:1.4}}.remember input,.confirm input{{margin-top:3px;accent-color:var(--accent)}}button{{width:100%;margin-top:22px;padding:12px;border:0;border-radius:3px;background:var(--accent-fill);color:#fff;font:inherit;font-weight:700;cursor:pointer}}button:disabled{{opacity:.65;cursor:wait}}#error{{color:var(--error);min-height:1.5em;margin-bottom:0}}@media(prefers-reduced-motion:no-preference){{button{{transition:opacity .15s}}}}
</style></head><body><main><div class="mark">BUSBAR</div><h1>Connect to Busbar</h1><p>Enter your server address and admin password.</p><form id="form"><label for="server">Server address</label><input id="server" name="server" type="text" autocomplete="url" value="{server}" required><label for="password">Admin password</label><input id="password" name="password" type="password" autocomplete="current-password" required><label class="remember"><input id="remember" type="checkbox"><span>Remember the password on this computer</span></label><div id="warning" {warning_hidden}><label class="confirm"><input id="allow" type="checkbox"><span>This connection is not encrypted. Your password can be read on the way.</span></label></div><button id="connect">Connect</button><p id="error" role="alert" aria-live="polite">{error}</p></form></main><script>
const form=document.getElementById('form'),server=document.getElementById('server'),warning=document.getElementById('warning'),allow=document.getElementById('allow'),button=document.getElementById('connect');function showWarning(){{const value=server.value.trim();let host='';try{{host=new URL(value.includes('://')?value:'http://'+value).hostname.toLowerCase()}}catch{{}}const parts=host.split('.').map(Number),first=parts[0],second=parts[1];const local=host==='localhost'||host.endsWith('.localhost')||host==='::1'||host.startsWith('fc')||host.startsWith('fd')||host.startsWith('fe80')||first===10||first===127||first===192&&second===168||first===172&&second>=16&&second<=31;warning.hidden=!value.toLowerCase().startsWith('http://')||local;if(warning.hidden)allow.checked=false}}server.addEventListener('input',showWarning);showWarning();form.addEventListener('submit',event=>{{event.preventDefault();document.getElementById('error').textContent='';if(!window.busbarPost){{document.getElementById('error').textContent='Connect page is unavailable.';return}}if(!warning.hidden&&!allow.checked){{document.getElementById('error').textContent='Confirm the security warning before connecting.';return}}button.disabled=true;button.textContent='Connecting…';window.busbarPost(JSON.stringify({{type:'connect',server:server.value,password:document.getElementById('password').value,remember:document.getElementById('remember').checked,allowInsecure:allow.checked}}))}});
</script></body></html>"##)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses_normalize_and_reject_credentials_or_schemes() {
        assert_eq!(normalize_server("localhost:20128/path/"), Ok("http://localhost:20128".into()));
        assert_eq!(normalize_server("192.168.1.4:8080/foo"), Ok("http://192.168.1.4:8080".into()));
        assert_eq!(normalize_server("127.0.0.1"), Ok("http://127.0.0.1".into()));
        assert_eq!(normalize_server("8.8.8.8"), Ok("https://8.8.8.8".into()));
        assert_eq!(normalize_server("203.0.113.10:8080"), Ok("https://203.0.113.10:8080".into()));
        assert_eq!(normalize_server("2001:db8::1"), Ok("https://[2001:db8::1]".into()));
        assert_eq!(normalize_server("::1"), Ok("http://[::1]".into()));
        assert_eq!(normalize_server("example.com/path/"), Ok("https://example.com".into()));
        assert_eq!(normalize_server("example.com/path?token=private"), Ok("https://example.com".into()));
        assert_eq!(normalize_server("[2001:db8::1]:8123/"), Ok("https://[2001:db8::1]:8123".into()));
        assert_eq!(normalize_server("https://user:pass@example.com:abc").unwrap_err(), "Server address cannot include credentials and must have a host.");
        assert!(normalize_server("https://user:pass@example.com").is_err());
        assert!(normalize_server("ftp://example.com").is_err());
        assert!(normalize_server("http://[::1").is_err());
        assert!(normalize_server("https://example.com:65536").is_err());
        assert!(normalize_server("https://example.com:abc").is_err());
        assert!(normalize_server("https://example.com:0").is_err());
    }

    #[test]
    fn origin_match_requires_same_scheme_host_and_port() {
        assert!(same_origin("https://example.com/a", "https://example.com"));
        assert!(same_origin("https://example.com:443/a", "https://example.com"));
        assert!(!same_origin("https://example.com.evil/a", "https://example.com"));
        assert!(!same_origin("http://example.com", "https://example.com"));
        assert!(!same_origin("https://example.com:8443", "https://example.com"));
    }

    #[test]
    fn on_close_only_changes_preference() {
        let path = std::env::temp_dir().join(format!("busbar-app-close-{}.json", std::process::id()));
        let app = App::with_settings_path(true, None, path.clone());
        assert!(matches!(app.handle(Command::OnClose(CloseAction::Quit)), Effect::None));
        assert_eq!(app.close_action(), CloseAction::Quit);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn public_http_requires_confirmation() {
        assert!(is_public_http("http://203.0.113.10"));
        assert!(!is_public_http("http://127.0.0.1:20128"));
        assert!(!is_public_http("http://192.168.1.2"));
    }

    #[test]
    fn script_escapes_script_breakouts_and_unicode_separators() {
        let script = login_script("https://example.com", "'\\</script>\u{2028}\u{2029}", true);
        assert!(!script.contains("</script>"));
        assert!(script.contains("\\u003c/script\\u003e"));
        assert!(script.contains("\\u2028") && script.contains("\\u2029"));
    }

    #[test]
    fn start_page_selects_saved_server_only_in_remote_mode() {
        let dir = std::env::temp_dir().join(format!("busbar-app-start-{}", std::process::id()));
        let path = dir.join("settings.json");
        let settings = Settings { server: Some("https://remote.example".into()), ..Settings::default() };
        settings.save(&path).unwrap();
        let app = App::with_settings_path(true, None, path.clone());
        assert!(matches!(app.start_page(), Page::Url(server) if server == "https://remote.example"));
        let local = App::with_settings_path(false, None, path.clone());
        assert!(matches!(local.start_page(), Page::Html(_)));
        let local = App::with_settings_path(false, Some("http://127.0.0.1:20128"), path.clone());
        assert!(matches!(local.start_page(), Page::Url(server) if server == "http://127.0.0.1:20128"));
        assert!(local.menu().iter().any(|item| item.command == Command::QuitAndStop));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn choosing_a_server_shows_the_form_and_keeps_the_saved_one() {
        let dir = std::env::temp_dir().join(format!("busbar-app-choose-{}", std::process::id()));
        let path = dir.join("settings.json");
        Settings { server: Some("https://remote.example".into()), ..Settings::default() }.save(&path).unwrap();
        // A window on the local gateway can be sent to the form too.
        let app = App::with_settings_path(false, Some("http://127.0.0.1:20128"), path.clone());
        assert!(matches!(app.choose_server(), Effect::Load(Page::Html(page)) if page.contains(r#"value="https://remote.example""#)));
        assert!(app.accepts_message_source("about:blank"));
        assert_eq!(Settings::load(&path).server.as_deref(), Some("https://remote.example"));
        let connect = json!({"type": "connect", "server": "https://busbar-choose.invalid", "password": "x", "remember": true});
        assert!(matches!(app.on_message(&connect.to_string()), Effect::Load(Page::Url(server)) if server == "https://busbar-choose.invalid"));
        assert_eq!(Settings::load(&path).server.as_deref(), Some("https://busbar-choose.invalid"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn html_error_is_escaped_as_text() {
        let page = connect_page_with_error("<script>alert('x')</script>");
        assert!(page.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;"));
        assert!(!page.contains("<script>alert"));
    }

    #[test]
    fn failed_and_locked_login_result_does_not_store_password() {
        let server = format!("https://busbar-login-{}.invalid", std::process::id());
        let path = std::env::temp_dir().join(format!("busbar-login-settings-{}.json", std::process::id()));
        let app = App::with_settings_path(true, Some(&server), path.clone());
        assert!(matches!(app.on_login_result(&server, 401, "secret", true, None), Effect::Load(Page::Html(_))));
        assert!(matches!(app.on_login_result(&server, 429, "secret", true, None), Effect::Load(Page::Html(_))));
        assert!(matches!(app.on_load_failed(&format!("{server}/dashboard"), "offline"), Effect::Load(Page::Html(_))));
        assert!(matches!(app.on_load_failed("https://other.invalid", "offline"), Effect::None));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn first_hide_notice_is_persisted_once() {
        let path = std::env::temp_dir().join(format!("busbar-app-notice-{}.json", std::process::id()));
        let app = App {
            state: Mutex::new(AppState {
                settings: Settings::default(), settings_path: path.clone(), remote_mode: true,
                local_server: None, local_port: None, pending_password: None, saved_password_attempted: false, remember_password: false,
                choose_server: false,
            }),
        };
        assert!(app.first_hide_notice().is_some());
        assert!(app.first_hide_notice().is_none());
        assert!(Settings::load(&path).notice_shown);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn manual_connect_attempt_is_not_retried_after_redirect() {
        let server = format!("https://busbar-app-test-{}.invalid", std::process::id());
        let path = std::env::temp_dir().join(format!("busbar-app-login-{}.json", std::process::id()));
        let app = App::with_settings_path(true, None, path.clone());
        let message = json!({"type": "connect", "server": server, "password": "secret", "remember": false});
        let effect = app.on_message(&message.to_string());
        assert!(matches!(effect, Effect::Load(Page::Url(server)) if server == format!("https://busbar-app-test-{}.invalid", std::process::id())));
        let login_url = format!("{server}/login");
        assert!(app.on_loaded(&login_url).is_some());
        assert!(app.on_loaded(&login_url).is_none());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn settings_round_trip_and_default_close_action() {
        let dir = std::env::temp_dir().join(format!("busbar-app-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut settings = Settings::load(&path);
        assert_eq!(settings.close_action, CloseAction::Tray);
        settings.server = Some("https://example.com".into());
        settings.notice_shown = true;
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("password"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn menu_items_follow_mode_and_close_selection() {
        let path = std::env::temp_dir().join(format!("busbar-app-menu-{}.json", std::process::id()));
        let app = App::with_settings_path(true, None, path.clone());
        let menu = app.menu();
        assert!(menu.iter().any(|item| item.label == "Switch server"));
        assert!(!menu.iter().any(|item| item.label == "Quit and stop the server"));
        assert!(menu.iter().any(|item| item.command == Command::OnClose(CloseAction::Tray) && item.checked));
        let local = App {
            state: Mutex::new(AppState {
                settings: Settings::default(), settings_path: PathBuf::new(), remote_mode: false,
                local_server: Some("http://127.0.0.1:20128".into()), local_port: Some(20128),
                pending_password: None, saved_password_attempted: false, remember_password: false, choose_server: false,
            }),
        };
        assert!(local.menu().iter().any(|item| item.label == "Quit and stop the server"));
        let _ = fs::remove_file(path);
    }
}
