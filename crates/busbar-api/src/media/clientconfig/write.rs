//! The write path: path guard, in-order patching, timestamped backup and an
//! atomic replace. A file that already has the target content is not touched.

use std::{fs, io::Write as _, path::Path};
#[cfg(unix)]
use std::{os::unix::fs::OpenOptionsExt, os::unix::fs::PermissionsExt};

use super::{Edit, FilePlan, Format, Op, TargetFile, jsonc, toml, yaml};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Result {
    /// Backup file names (relative to the config directory), in write order.
    pub backups: Vec<String>,
    /// False when every file was already in the target state.
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    BaseMissing(String),
    BackupCollision(String),
    Other(String),
}

fn other(detail: impl Into<String>) -> WriteError {
    WriteError::Other(detail.into())
}

fn invalid_path_component(component: &str) -> bool {
    let name = component.rsplit(['/', '\\']).next().unwrap_or(component);
    let trimmed = name.trim_end_matches([' ', '.']);
    trimmed != name
        || name.contains(':')
        || [
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ]
        .iter()
        .any(|reserved| {
            trimmed
                .split('.')
                .next()
                .is_some_and(|stem| stem.eq_ignore_ascii_case(reserved))
        })
}

/// Refuses a final component that is a link or not a regular file, and a
/// config directory whose canonical path differs from where the file resolves.
pub(super) fn guard(target: &TargetFile) -> std::result::Result<bool, WriteError> {
    let Ok(relative) = target.path.strip_prefix(&target.dir) else {
        return Err(other("clientconfig: invalid target path"));
    };
    if target.path.parent() != Some(target.dir.as_path())
        || relative
            .to_string_lossy()
            .split(['/', '\\'])
            .any(|component| component.split(['/', '\\']).any(invalid_path_component))
        || relative.as_os_str().is_empty()
    {
        return Err(other("clientconfig: invalid target path"));
    }
    let base = fs::canonicalize(&target.dir)
        .map_err(|_| WriteError::BaseMissing(target.dir.display().to_string()))?;
    match fs::symlink_metadata(&target.path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(other(format!(
            "clientconfig: symlink ancestor: final component is a link: {}",
            target.path.display()
        ))),
        Ok(meta) if !meta.is_file() => Err(other(format!(
            "clientconfig: target is not a regular file: {}",
            target.path.display()
        ))),
        Ok(_) => {
            let resolved =
                fs::canonicalize(&target.path).map_err(|error| other(error.to_string()))?;
            if resolved.parent() != Some(&base) {
                return Err(other(format!(
                    "clientconfig: path escapes base directory: {}",
                    resolved.display()
                )));
            }
            Ok(true)
        }
        Err(_) => Ok(false),
    }
}

/// Creates the client's own directory when it has never run on this machine.
fn ensure_dir(target: &TargetFile) -> std::result::Result<(), WriteError> {
    if target.dir.exists() {
        return Ok(());
    }
    fs::create_dir_all(&target.dir).map_err(|error| {
        other(format!(
            "clientconfig: base directory does not exist: create {}: {error}",
            target.dir.display()
        ))
    })
}

fn empty_document(format: Format) -> &'static str {
    match format {
        Format::Jsonc | Format::Yaml => "{}",
        Format::Toml => "",
    }
}

pub(super) fn patch(
    format: Format,
    text: &str,
    edit: &Edit,
) -> std::result::Result<String, String> {
    let path: Vec<&str> = edit.path.iter().map(String::as_str).collect();
    match (format, &edit.op) {
        (Format::Jsonc, Op::Delete) => jsonc::delete(text, &path),
        (Format::Jsonc, Op::Str(value)) => {
            if !edit.create && !has_jsonc_key(text, &path) {
                return Ok(text.to_owned());
            }
            jsonc::set(text, &path, &jsonc::quote(value))
        }
        (Format::Jsonc, Op::Literal(raw)) => {
            if !edit.create && !has_jsonc_key(text, &path) {
                return Ok(text.to_owned());
            }
            jsonc::set(text, &path, raw)
        }
        (Format::Toml, Op::Delete) => toml::delete(text, &edit.path),
        (Format::Toml, Op::Str(value)) => toml::set_string(text, &edit.path, value),
        (Format::Toml, Op::Literal(raw)) => toml::set_json(text, &edit.path, raw),
        (Format::Yaml, op) if !yaml::valid_document(text) => {
            if !text.contains("providers:") && !text.contains('\t') {
                patch_yaml_op(text, &path, op)
            } else {
                Err("config parse failure: invalid YAML document".into())
            }
        }
        (Format::Yaml, Op::Delete) => match path.as_slice() {
            ["providers", name] => yaml::delete_provider(text, name),
            _ => Err(format!("unsupported structure: {path:?}")),
        },
        (Format::Yaml, Op::Literal(raw)) => match path.as_slice() {
            ["providers", name] => yaml::set_provider(text, name, raw),
            _ => Err(format!("unsupported structure: {path:?}")),
        },
        (Format::Yaml, Op::Str(value)) => match path.as_slice() {
            [key] => yaml::set_root_string(text, key, value),
            _ => Err("unsupported structure: yaml scalar edit".into()),
        },
    }
}

fn patch_yaml_op(text: &str, path: &[&str], op: &Op) -> std::result::Result<String, String> {
    match (path, op) {
        (["providers", name], Op::Delete) => yaml::delete_provider(text, name),
        (["providers", name], Op::Literal(raw)) => yaml::set_provider(text, name, raw),
        _ => Err(format!("unsupported structure: {path:?}")),
    }
}
fn has_jsonc_key(text: &str, path: &[&str]) -> bool {
    jsonc::parse(text)
        .ok()
        .is_some_and(|root| jsonc::find(&root, path).is_some())
}

fn backup_name(name: &str) -> String {
    format!(
        "{name}.bak.{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ")
    )
}

fn write_backup(dir: &Path, name: &str, content: &[u8]) -> std::result::Result<String, WriteError> {
    write_backup_with_stem(dir, name, content, &backup_name(name))
}

fn write_backup_with_stem(
    dir: &Path,
    name: &str,
    content: &[u8],
    stem: &str,
) -> std::result::Result<String, WriteError> {
    for attempt in 0..8 {
        let candidate = if attempt == 0 {
            stem.to_owned()
        } else {
            format!("{stem}-{attempt}")
        };
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        match options.open(dir.join(&candidate)) {
            Ok(mut handle) => {
                busbar_core::platform::restrict_to_user(&dir.join(&candidate));
                #[cfg(unix)]
                let result = handle
                    .set_permissions(fs::Permissions::from_mode(0o600))
                    .and_then(|()| handle.write_all(content))
                    .and_then(|()| handle.sync_all());
                #[cfg(not(unix))]
                let result = handle.write_all(content).and_then(|()| handle.sync_all());
                if let Err(error) = result {
                    drop(handle);
                    let _ = fs::remove_file(dir.join(&candidate));
                    return Err(other(format!("clientconfig: write failed: {error}")));
                }
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(other(format!("clientconfig: write failed: {error}"))),
        }
    }
    Err(WriteError::BackupCollision(format!(
        "clientconfig: backup name collision: {name} after 8 attempts"
    )))
}

fn write_atomic(target: &Path, content: &[u8], existed: bool) -> std::io::Result<()> {
    write_atomic_with(
        target,
        content,
        existed,
        |temp, content| temp.write_all(content),
        |temp| temp.as_file().sync_all(),
        |temp, target| temp.persist(target).map(|_| ()).map_err(|error| error.error),
    )
}

pub(super) fn write_atomic_with(
    target: &Path,
    content: &[u8],
    existed: bool,
    write: impl FnOnce(&mut tempfile::NamedTempFile, &[u8]) -> std::io::Result<()>,
    sync: impl FnOnce(&tempfile::NamedTempFile) -> std::io::Result<()>,
    persist: impl FnOnce(tempfile::NamedTempFile, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::Builder::new()
        .prefix(".busbar-")
        .tempfile_in(dir)?;
    write(&mut temp, content)?;
    sync(&temp)?;
    #[cfg(unix)]
    {
        let mode = if existed {
            fs::metadata(target)?.permissions().mode() & 0o777
        } else {
            0o600
        };
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    if !existed {
        busbar_core::platform::restrict_to_user(temp.path());
    }
    persist(temp, target)?;
    Ok(())
}

/// One file: returns `(changed, backup)`.
fn apply_one(plan: &FilePlan) -> std::result::Result<(bool, Option<String>), WriteError> {
    let target = &plan.file;
    ensure_dir(target)?;
    let existed = guard(target)?;
    let old = if existed {
        fs::read_to_string(&target.path).map_err(|error| other(error.to_string()))?
    } else {
        String::new()
    };
    if plan.remove_file {
        if existed {
            fs::remove_file(&target.path).map_err(|error| other(error.to_string()))?;
        }
        return Ok((existed, None));
    }
    let mut current = if old.is_empty() {
        empty_document(target.format).to_owned()
    } else {
        old.clone()
    };
    for edit in &plan.edits {
        current = patch(target.format, &current, edit)
            .map_err(|error| other(format!("{}: {error}", target.purpose)))?;
    }
    if current == old {
        return Ok((false, None));
    }
    // An empty result mirrors an empty start unless it is TOML, whose empty
    // document is genuinely zero bytes (a reset that deleted the last key).
    if old.len() > 1024 * 1024 {
        tracing::warn!(path = %target.path.display(), "large client config file; patch may use substantial memory");
    }
    if current.is_empty() && (old.is_empty() || target.format != Format::Toml) {
        return Ok((false, None));
    }
    let name = target
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let backup = existed
        .then(|| write_backup(&target.dir, &name, old.as_bytes()))
        .transpose()?;
    write_atomic(&target.path, current.as_bytes(), existed)
        .map_err(|error| other(format!("{}: write {name}: {error}", target.purpose)))?;
    Ok((true, backup))
}

pub(super) fn apply_plans(plans: &[FilePlan]) -> std::result::Result<Result, WriteError> {
    let mut result = Result::default();
    for plan in plans {
        // A plan with no edits (a client with two files, one untouched) writes nothing.
        if plan.edits.is_empty() && !plan.remove_file {
            continue;
        }
        match apply_one(plan) {
            Ok((changed, backup)) => {
                result.changed |= changed;
                result.backups.extend(backup);
            }
            Err(WriteError::Other(detail) | WriteError::BackupCollision(detail))
                if !result.backups.is_empty() => {
                // A two-file client can fail on the second after the first changed.
                return Err(other(format!(
                    "{} after {} file(s) changed (backups: {:?}): {detail}",
                    plan.file.purpose,
                    result.backups.len(),
                    result.backups
                )));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(result)
}

pub(super) fn remove_file(target: &TargetFile) -> std::result::Result<bool, WriteError> {
    let existed = target.path.exists();
    if existed {
        fs::remove_file(&target.path).map_err(|error| other(error.to_string()))?;
    }
    Ok(existed)
}
