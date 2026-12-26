//! Go `connect_saved.go`: the masked key the report shows, the default key
//! name, and the `--save` dotenv file that is bound to one server.

use std::path::PathBuf;

use super::{
    errors::ConnectError,
    password::{EnvFn, PASSWORD_ENV_VAR},
};

/// Never reveals the middle of the key.
pub fn mask_connect_key(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 12 {
        return "****".to_owned();
    }
    let head: String = chars[..6].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

#[cfg(unix)]
fn hostname() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for `buffer.len()` bytes.
    let ok = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } == 0;
    if !ok {
        return String::new();
    }
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

#[cfg(not(unix))]
fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// "cli-<hostname>", capped so a long hostname cannot produce a name the server refuses.
pub fn default_key_name() -> String {
    let host = hostname();
    let host = if host.trim().is_empty() { "localhost".to_owned() } else { host };
    let mut name = format!("cli-{host}");
    if name.len() > 64 {
        let mut end = 64;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    name
}

fn data_dir_name() -> &'static str {
    if nr_core::config::is_busbar() { ".busbar" } else { ".9router" }
}

/// The dotenv file `--save` writes. `DATA_DIR` wins so a container and the CLI
/// agree on one location.
pub fn saved_path(env: &EnvFn) -> PathBuf {
    let data_dir = env("DATA_DIR");
    let data_dir = data_dir.trim();
    if !data_dir.is_empty() {
        return PathBuf::from(data_dir).join("connect.env");
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|home| !home.is_empty());
    match home {
        Some(home) => PathBuf::from(home).join(data_dir_name()).join("connect.env"),
        None => PathBuf::from(data_dir_name()).join("connect.env"),
    }
}

/// A value as `--save` wrote it (JSON-quoted), or the bare text of a hand-edited file.
fn unquote(value: &str) -> String {
    let value = value.trim();
    serde_json::from_str::<String>(value).unwrap_or_else(|_| value.to_owned())
}

fn dotenv_pairs(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.split('\n')
        .filter_map(|line| line.trim().split_once('='))
        .map(|(key, value)| (key.trim(), value))
}

/// The stored password, only for the server it was saved against, so a password
/// is never sent to a different host.
pub fn saved_password(server: &str, env: &EnvFn) -> String {
    let Ok(text) = std::fs::read_to_string(saved_path(env)) else {
        return String::new();
    };
    for (key, value) in dotenv_pairs(&text) {
        if key == "NINE_ROUTER_SERVER" && unquote(value) != server {
            return String::new();
        }
    }
    dotenv_pairs(&text)
        .find(|(key, _)| *key == PASSWORD_ENV_VAR)
        .map(|(_, value)| unquote(value))
        .unwrap_or_default()
}

fn json_quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

/// Writes the server-bound dotenv file, owner-only. The only unsolicited-looking
/// write in the command, which is why it happens only under `--save`.
pub fn save_password(server: &str, password: &str, env: &EnvFn) -> Result<PathBuf, ConnectError> {
    let path = saved_path(env);
    let body = format!(
        "NINE_ROUTER_SERVER={}\n{PASSWORD_ENV_VAR}={}\n",
        json_quote(server),
        json_quote(password)
    );
    nr_core::atomicfile::write_file(&path, body.as_bytes(), nr_core::atomicfile::FILE_PERM_KEY)
        .map_err(|error| ConnectError::other(format!("connect: save password: {error}")))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn data_dir_env(dir: &std::path::Path) -> EnvFn {
        let dir = dir.to_string_lossy().into_owned();
        Arc::new(move |name| if name == "DATA_DIR" { dir.clone() } else { String::new() })
    }

    #[test]
    fn mask_never_reveals_the_middle() {
        assert_eq!(mask_connect_key(""), "");
        assert_eq!(mask_connect_key("sk-short"), "****");
        assert_eq!(mask_connect_key("sk-connect-fixture-0000000000"), "sk-con…0000");
    }

    #[test]
    fn default_key_name_is_capped() {
        let name = default_key_name();
        assert!(name.starts_with("cli-") && name.len() <= 64, "{name}");
    }

    #[test]
    fn saved_password_round_trips_only_for_its_server() {
        let dir = tempfile::tempdir().unwrap();
        let env = data_dir_env(dir.path());
        let path = save_password("http://127.0.0.1:1", "pw \"quoted\"", &env).unwrap();
        assert_eq!(path, dir.path().join("connect.env"));
        assert_eq!(saved_password("http://127.0.0.1:1", &env), "pw \"quoted\"");
        assert_eq!(saved_password("http://127.0.0.1:2", &env), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
