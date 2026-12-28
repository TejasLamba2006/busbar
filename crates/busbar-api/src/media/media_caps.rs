use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub(super) const MAX_ITEMS: usize = 8;
pub(super) const MAX_ITEM_BYTES: u64 = 25 << 20;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct MediaInput {
    pub items: usize,
    pub bytes: u64,
    max_non_audio_video: u64,
}

pub(super) fn measure(body: &[u8], content_type: &str) -> Result<MediaInput, Response> {
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    let (usage, malformed) = if media_type.eq_ignore_ascii_case("multipart/form-data") {
        measure_multipart(body, content_type)
    } else {
        (
            measure_json(body).map_err(|message| {
                error(
                    StatusCode::BAD_REQUEST,
                    format!("malformed media request body: {message}"),
                )
            })?,
            None,
        )
    };
    if usage.max_non_audio_video > MAX_ITEM_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "media input too large: one item is {} bytes, the per-item limit is {} bytes",
                usage.max_non_audio_video, MAX_ITEM_BYTES
            ),
        ));
    }
    if usage.items > MAX_ITEMS {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "media input too large: request carries {} items, the limit is {}",
                usage.items, MAX_ITEMS
            ),
        ));
    }
    if let Some(message) = malformed {
        return Err(error(
            StatusCode::BAD_REQUEST,
            format!("malformed media request body: {message}"),
        ));
    }
    Ok(usage)
}

/// Walks the body once without building a tree: every string is borrowed from the input (Go
/// `measureJSONInput`), so measuring a cap-sized body does not copy it.
pub(super) fn measure_json(body: &[u8]) -> Result<MediaInput, String> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(MediaInput::default());
    }
    let mut usage = MediaInput::default();
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    serde::de::DeserializeSeed::deserialize(Walk { member: "", usage: &mut usage }, &mut deserializer)
        .and_then(|()| deserializer.end())
        .map_err(|error| error.to_string())?;
    Ok(usage)
}

/// The member name in effect (the key just read, inherited by array elements) and the running total.
struct Walk<'m, 'u> {
    member: &'m str,
    usage: &'u mut MediaInput,
}

impl<'de> serde::de::DeserializeSeed<'de> for Walk<'_, '_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for Walk<'_, '_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, text: &str) -> Result<(), E> {
        measure_text(text, self.member, self.usage);
        Ok(())
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            map.next_value_seed(Walk { member: &key, usage: &mut *self.usage })?;
        }
        Ok(())
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq
            .next_element_seed(Walk { member: self.member, usage: &mut *self.usage })?
            .is_some()
        {}
        Ok(())
    }
}

/// Counts `text` as one media item when it is a `data:` URI or a long base64 value of an image member.
fn measure_text(text: &str, member: &str, usage: &mut MediaInput) {
    let raw = if let Some((_, data)) = text.split_once(',').filter(|_| text.starts_with("data:")) {
        data
    } else if matches!(
        member.to_ascii_lowercase().as_str(),
        "image" | "images" | "image_url" | "mask" | "reference"
    ) && text.len() >= 1024
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_' | b'\n' | b'\r')
        })
    {
        text
    } else {
        return;
    };
    let data_meta = text.strip_prefix("data:").and_then(|value| value.split_once(','));
    let (audio_video, decoded) = if let Some((meta, encoded)) = data_meta {
        if meta.len() > 100 || !meta.contains('/') {
            return;
        }
        let media_type = meta.split(';').next().unwrap_or_default().to_ascii_lowercase();
        let audio_video = media_type.starts_with("audio/") || media_type.starts_with("video/");
        let decoded = if meta.to_ascii_lowercase().contains(";base64") {
            base64_decoded_len(encoded.as_bytes())
        } else {
            encoded.len() as u64
        };
        (audio_video, decoded)
    } else {
        (false, base64_decoded_len(raw.as_bytes()))
    };
    usage.items += 1;
    usage.bytes = usage.bytes.saturating_add(decoded);
    if !audio_video {
        usage.max_non_audio_video = usage.max_non_audio_video.max(decoded);
    }
}

fn measure_multipart(body: &[u8], content_type: &str) -> (MediaInput, Option<String>) {
    let boundary = content_type
        .split(';')
        .skip(1)
        .find_map(|parameter| {
            let (key, value) = parameter.trim().split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("boundary")
                .then(|| value.trim().trim_matches('"'))
        })
        .filter(|boundary| !boundary.is_empty());
    let Some(boundary) = boundary else {
        return (
            MediaInput::default(),
            Some("missing multipart boundary".into()),
        );
    };
    let delimiter = format!("--{boundary}").into_bytes();
    let mut usage = MediaInput::default();
    let mut remaining = body;
    let mut parsed_terminator = false;
    while let Some(position) = find_bytes(remaining, &delimiter) {
        remaining = &remaining[position + delimiter.len()..];
        if remaining.starts_with(b"--") {
            parsed_terminator = true;
            break;
        }
        remaining = remaining.strip_prefix(b"\r\n").unwrap_or(remaining);
        let Some(header_end) = find_bytes(remaining, b"\r\n\r\n") else {
            return (usage, Some("malformed multipart headers".into()));
        };
        let headers = &remaining[..header_end];
        if !mime_header_block_is_valid(headers) {
            return (usage, Some("malformed multipart headers".into()));
        }
        let body_start = header_end + 4;
        let Some(body_end) = find_bytes(&remaining[body_start..], &delimiter) else {
            return (usage, Some("unterminated multipart part".into()));
        };
        let part_data = remaining[body_start..body_start + body_end]
            .strip_suffix(b"\r\n")
            .unwrap_or(&remaining[body_start..body_start + body_end]);
        let header_text = String::from_utf8_lossy(headers).to_ascii_lowercase();
        let media_field = [
            "name=\"file\"",
            "name=\"image\"",
            "name=\"audio\"",
            "name=\"video\"",
            "name=\"input\"",
            "name=\"source\"",
            "name=\"mask\"",
            "name=\"reference\"",
        ]
        .iter()
        .any(|name| header_text.contains(name));
        if media_field || header_text.contains("filename=") {
            usage.items += 1;
            usage.bytes = usage.bytes.saturating_add(part_data.len() as u64);
            if !is_audio_video(&header_text) {
                usage.max_non_audio_video = usage.max_non_audio_video.max(part_data.len() as u64);
            }
        }
        remaining = &remaining[body_start + body_end..];
    }
    if !parsed_terminator {
        return (usage, Some("malformed multipart body".into()));
    }
    (usage, None)
}

/// Go `textproto.ReadMIMEHeader`: every line is `Token: value`, and only a folded line may start
/// with whitespace (never the first one). The lanes stop at the first part this rejects.
fn mime_header_block_is_valid(headers: &[u8]) -> bool {
    headers.is_empty() || headers.split(|byte| *byte == b'\n').enumerate().all(|(index, line)| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.first().is_some_and(|byte| matches!(byte, b' ' | b'\t')) {
            return index > 0;
        }
        let Some(colon) = line.iter().position(|byte| *byte == b':') else {
            return false;
        };
        colon > 0
            && line[..colon].iter().all(|byte| {
                byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte)
            })
    })
}

fn is_audio_video(headers: &str) -> bool {
    let content_type = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-type")
            .then(|| value.trim().to_ascii_lowercase())
    });
    if content_type
        .as_deref()
        .is_some_and(|value| value.starts_with("audio/") || value.starts_with("video/"))
    {
        return true;
    }
    let filename = headers
        .lines()
        .find_map(|line| {
            let (_, value) = line.split_once("filename=")?;
            Some(value.trim_matches(['"', '\'']).to_ascii_lowercase())
        })
        .unwrap_or_default();
    [
        ".mp3", ".wav", ".m4a", ".ogg", ".opus", ".flac", ".webm", ".aac", ".weba", ".mp4", ".mov",
        ".mkv", ".avi",
    ]
    .iter()
    .any(|extension| filename.ends_with(extension))
}

fn base64_decoded_len(raw: &[u8]) -> u64 {
    let mut symbols = 0_u64;
    let mut padding = 0_u64;
    for byte in raw {
        match byte {
            b'=' => padding += 1,
            b'\r' | b'\n' | b' ' | b'\t' | b'\x0c' | b'\x0b' => {}
            _ => symbols += 1,
        }
    }
    let total = symbols + padding;
    if total.is_multiple_of(4) {
        (total / 4 * 3).saturating_sub(padding)
    } else {
        total * 3 / 4
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    let message = message.into();
    let (kind, code) = match status {
        StatusCode::PAYLOAD_TOO_LARGE => ("invalid_request_error", "payload_too_large"),
        StatusCode::BAD_REQUEST => ("invalid_request_error", "bad_request"),
        _ => ("server_error", "internal_server_error"),
    };
    (
        status,
        Json(json!({"error":{"message":message,"type":kind,"code":code}})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{MediaInput, measure, measure_multipart};

    // The item-count half of Go `TestMeasureJSONInput_DoesNotDuplicateTheBody`; its live-heap half
    // is Go runtime internals (`runtime.MemStats`), waived in docs/waivers/apib.json.
    #[test]
    fn measures_a_cap_sized_body_with_one_item() {
        use base64::Engine;
        let payload = base64::engine::general_purpose::STANDARD.encode(vec![b'a'; 8 << 20]);
        let body = format!(r#"{{"model":"m","prompt":"p","image":"data:image/png;base64,{payload}"}}"#);
        let usage = measure(body.as_bytes(), "application/json").unwrap();
        assert_eq!(usage.items, 1);
        assert_eq!(usage.bytes, 8 << 20);
        // Nested arrays inherit the member name and scalars are skipped.
        let nested = br#"{"images":["data:audio/wav;base64,QUJD",{"mask":"data:image/png;base64,QUJD"}],"n":1,"ok":true,"x":null}"#;
        assert_eq!(measure(nested, "application/json").unwrap().items, 2);
        assert!(measure(br#"{"image":"x"} trailing"#, "application/json").is_err());
    }

    #[test]
    fn measures_data_uri_bytes_and_multipart_file_parts() {
        assert_eq!(
            measure(
                br#"{"image":"data:image/png;base64,QUJD"}"#,
                "application/json"
            )
            .unwrap(),
            MediaInput {
                items: 1,
                bytes: 3,
                max_non_audio_video: 3
            }
        );
        let boundary = "abc";
        let body = b"--abc\r\nContent-Disposition: form-data; name=\"file\"; filename=\"x.wav\"\r\n\r\n1234\r\n--abc--\r\n";
        assert_eq!(
            measure(body, &format!("multipart/form-data; boundary={boundary}")).unwrap(),
            MediaInput {
                items: 1,
                bytes: 4,
                max_non_audio_video: 0
            }
        );
    }

    #[test]
    fn malformed_multipart_retains_partial_count_and_audio_video_size_is_exempt() {
        let malformed = b"--abc\r\nContent-Disposition: form-data; name=\"image\"; filename=\"x.png\"\r\n\r\n123\r\n--abc\r\n";
        assert!(measure(malformed, "multipart/form-data; boundary=abc").is_err());
        let (partial, error) = measure_multipart(malformed, "multipart/form-data; boundary=abc");
        assert_eq!(partial.items, 1);
        assert!(error.is_some());

        let audio = b"--abc\r\nContent-Disposition: form-data; name=\"file\"; filename=\"recording.wav\"\r\nContent-Type: audio/wav\r\n\r\n";
        let mut body = audio.to_vec();
        body.resize(body.len() + (25 << 20) + 1, b'a');
        body.extend_from_slice(b"\r\n--abc--\r\n");
        let usage = measure(&body, "multipart/form-data; boundary=abc").unwrap();
        assert_eq!(usage.items, 1);
    }
}
