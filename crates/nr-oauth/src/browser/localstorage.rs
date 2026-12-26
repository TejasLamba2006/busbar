use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, thiserror::Error)]
#[error("no localStorage value was found for that origin")]
pub struct Error;

pub fn read(profile: &Path, origin: &str, key: &str) -> Result<String, Error> {
    let directory = profile.join("Local Storage/leveldb");
    let entries = fs::read_dir(directory).map_err(|_| Error)?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file()
            || !matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("ldb" | "log")
            )
        {
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        if let Some(value) = find_value(&bytes, origin.as_bytes(), key.as_bytes()) {
            return Ok(value);
        }
    }
    Err(Error)
}

fn find_value(data: &[u8], origin: &[u8], key: &[u8]) -> Option<String> {
    let mut offset: usize = 0;
    while offset
        .saturating_add(origin.len())
        .saturating_add(key.len())
        < data.len()
    {
        let start = data[offset..]
            .windows(origin.len())
            .position(|window| window == origin)?
            + offset;
        offset = start + origin.len();
        let gap = data[offset..].iter().position(|byte| *byte == key[0])? + offset;
        if gap.saturating_add(key.len()) >= data.len() {
            return None;
        }
        if &data[gap..gap + key.len()] != key {
            offset = gap + 1;
            continue;
        }
        if let Some(value) = read_json_string(&data[gap + key.len()..]) {
            return Some(value);
        }
        offset = gap + key.len();
    }
    None
}

fn read_json_string(data: &[u8]) -> Option<String> {
    let window = &data[..data.len().min(4096)];
    if let Some(object) = window
        .windows(br#"{"value":""#.len())
        .position(|bytes| bytes == br#"{"value":""#)
    {
        let start = object + br#"{"value":""#.len();
        let end = window[start..].iter().position(|byte| *byte == b'"')? + start;
        return Some(String::from_utf8_lossy(&window[start..end]).into_owned());
    }
    if window
        .windows(br#"{"value":null"#.len())
        .any(|bytes| bytes == br#"{"value":null"#)
    {
        return None;
    }
    let trimmed = window
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))?;
    if window[trimmed] != b'"' {
        return None;
    }
    let start = trimmed + 1;
    let end = window[start..].iter().position(|byte| *byte == b'"')? + start;
    Some(String::from_utf8_lossy(&window[start..end]).into_owned())
}

pub fn profile_from_cookie_db(path: &Path) -> PathBuf {
    let Some(mut profile) = path.parent() else {
        return path.to_path_buf();
    };
    if profile
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("Network"))
    {
        profile = profile.parent().unwrap_or(profile);
    }
    profile.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    // go: internal/browsercookies/localstorage_test.go::TestProfileFromCookieDBFindsTheLocalStorageProfile
    #[test]
    fn reads_profile_leveldb_origin_token() {
        let root = tempfile::tempdir().expect("profile root");
        let profile = root.path().join("User Data/Default");
        let network = profile.join("Network");
        let storage = profile.join("Local Storage/leveldb");
        fs::create_dir_all(&network).expect("network");
        fs::create_dir_all(&storage).expect("leveldb");
        let cookie_db = network.join("Cookies");
        fs::write(&cookie_db, b"SQLite format 3").expect("cookie database");
        fs::write(
            storage.join("000005.log"),
            b"https://chat.deepseek.com\0userToken\x01{\"value\":\"THE-REAL-TOKEN\",\"__version\":\"0\"}",
        )
        .expect("record");
        let derived = profile_from_cookie_db(&cookie_db);
        assert_eq!(derived, profile);
        assert_eq!(
            read(&derived, "https://chat.deepseek.com", "userToken").expect("token"),
            "THE-REAL-TOKEN"
        );
    }
    // go: internal/browsercookies/localstorage_test.go::TestReadLocalStorageSignedOutProfileHasNoCredential
    #[test]
    fn signed_out_profile_has_no_credential() {
        let root = tempfile::tempdir().expect("profile");
        let storage = root.path().join("Local Storage/leveldb");
        fs::create_dir_all(&storage).expect("leveldb");
        fs::write(
            storage.join("000005.log"),
            b"https://chat.deepseek.com\0userToken\x01{\"value\":null,\"__version\":\"0\"}",
        )
        .expect("record");
        let token = read(root.path(), "https://chat.deepseek.com", "userToken");
        assert!(token.is_err());
        assert!(
            token
                .unwrap_err()
                .to_string()
                .contains("no localStorage value")
        );
    }
}
