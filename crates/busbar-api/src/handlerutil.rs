//! Port of Go `internal/handlerutil`: the helpers every handler shares that have no better home
//! in a Rust crate of their own (SSRF host classification, session-id headers, body rewrites).

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

/// Header names that carry a client session id, in priority order.
pub const SESSION_HEADER_KEYS: [&str; 8] = [
    "x-claude-code-session-id",
    "x-session-id",
    "session-id",
    "session_id",
    "x-amp-thread-id",
    "x-opencode-session",
    "x-opencode-session-id",
    "x-session-affinity",
];

/// First non-blank session header, trimmed (Go `ExtractSessionID`).
pub fn extract_session_id(headers: &HeaderMap) -> String {
    SESSION_HEADER_KEYS
        .iter()
        .filter_map(|name| headers.get(*name))
        .filter_map(|value| value.to_str().ok())
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Copy of `body` with `"model"` set; the original bytes when `body` is not a JSON object.
pub fn update_model_in_body(body: &[u8], model: &str) -> Vec<u8> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(mut object)) => {
            object.insert("model".into(), Value::String(model.to_owned()));
            serde_json::to_vec(&object).unwrap_or_else(|_| body.to_vec())
        }
        _ => body.to_vec(),
    }
}

/// Applies a provider's auth scheme: `bearer` and unknown schemes send `Bearer <key>`, `raw`
/// sends the key bare. A custom header only applies to the two named schemes.
pub fn set_auth_header(
    headers: &mut HeaderMap,
    api_key: &str,
    auth_header: &str,
    auth_scheme: &str,
) {
    let name = if auth_header.is_empty() {
        "Authorization"
    } else {
        auth_header
    };
    let (name, value) = match auth_scheme {
        "bearer" => (name, format!("Bearer {api_key}")),
        "raw" => (name, api_key.to_owned()),
        _ => ("Authorization", format!("Bearer {api_key}")),
    };
    if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::try_from(value)) {
        headers.insert(name, value);
    }
}

/// First `n` characters of `s`; all of `s` when it is shorter. Cuts on characters, never bytes,
/// so a masked value always stays valid UTF-8.
pub fn rune_prefix(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(end, _)| &s[..end])
}

/// Last `n` characters of `s`; all of `s` when it is shorter.
pub fn rune_suffix(s: &str, n: usize) -> &str {
    let count = s.chars().count();
    if n >= count {
        return s;
    }
    s.char_indices()
        .nth(count - n)
        .map_or(s, |(start, _)| &s[start..])
}

pub mod ssrf {
    //! Static (no DNS) half of Go `AssertPublicURL`: names and numeric groups, so textual IPv6
    //! forms cannot bypass the check.

    const BLOCKED_HOSTNAMES: [&str; 3] = ["localhost", "ip6-localhost", "ip6-loopback"];
    const BLOCKED_SUFFIXES: [&str; 3] = [".internal", ".local", ".localhost"];
    /// (network, mask bits)
    const BLOCKED_IPV4: [(u32, u32); 7] = [
        (ip4(0, 0, 0, 0), 8),
        (ip4(10, 0, 0, 0), 8),
        (ip4(100, 64, 0, 0), 10),
        (ip4(127, 0, 0, 0), 8),
        (ip4(169, 254, 0, 0), 16),
        (ip4(172, 16, 0, 0), 12),
        (ip4(192, 168, 0, 0), 16),
    ];

    const fn ip4(a: u32, b: u32, c: u32, d: u32) -> u32 {
        (a << 24) | (b << 16) | (c << 8) | d
    }

    /// Strict dotted-quad: four canonical decimal octets, no leading zeros.
    pub fn ipv4_to_int(host: &str) -> Option<u32> {
        let parts = host.split('.').collect::<Vec<_>>();
        if parts.len() != 4 {
            return None;
        }
        let mut ip = 0_u32;
        for part in parts {
            if part.is_empty()
                || !part.bytes().all(|b| b.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
            {
                return None;
            }
            ip = (ip << 8) | part.parse::<u8>().ok().map(u32::from)?;
        }
        Some(ip)
    }

    fn is_blocked_ipv4_int(ip: u32) -> bool {
        BLOCKED_IPV4.iter().any(|&(network, bits)| {
            let mask = u32::MAX << (32 - bits);
            ip & mask == network & mask
        })
    }

    fn parse_hextets(text: &str) -> Option<Vec<u16>> {
        if text.is_empty() {
            return Some(Vec::new());
        }
        text.split(':')
            .map(|segment| {
                (!segment.is_empty()
                    && segment.len() <= 4
                    && segment.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u16::from_str_radix(segment, 16).ok())
                .flatten()
            })
            .collect()
    }

    /// Any textual IPv6 form (embedded dotted-IPv4 tail, `::` compression) as 8 groups.
    pub fn parse_ipv6_to_groups(raw: &str) -> Option<[u16; 8]> {
        let mut host = raw.to_ascii_lowercase();
        let mut v4_groups = Vec::new();
        let tail_start = host
            .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
            .map_or(0, |i| i + 1);
        let tail = &host[tail_start..];
        if tail.contains('.') {
            let v4 = ipv4_to_int(tail)?;
            v4_groups = vec![(v4 >> 16) as u16, (v4 & 0xFFFF) as u16];
            host.truncate(tail_start);
            if !host.ends_with("::") && host.ends_with(':') {
                host.pop();
            }
        }
        let parts = host.split("::").collect::<Vec<_>>();
        let groups = match parts.as_slice() {
            [head, tail] => {
                let (head, tail) = (parse_hextets(head)?, parse_hextets(tail)?);
                let missing = 8_usize.checked_sub(head.len() + tail.len() + v4_groups.len())?;
                [head, vec![0; missing], tail, v4_groups].concat()
            }
            [all] => [parse_hextets(all)?, v4_groups].concat(),
            _ => return None,
        };
        groups.try_into().ok()
    }

    pub fn is_blocked_ipv6_groups(g: &[u16; 8]) -> bool {
        let leading_zeros = |n: usize| g[..n].iter().all(|&group| group == 0);
        let low32 = (u32::from(g[6]) << 16) | u32::from(g[7]);
        if leading_zeros(7) && g[7] <= 1 {
            return true; // unspecified :: and loopback ::1
        }
        if g[0] & 0xFFC0 == 0xFE80 || g[0] & 0xFE00 == 0xFC00 {
            return true; // link-local fe80::/10, unique local fc00::/7
        }
        if leading_zeros(5) && g[5] == 0xFFFF {
            return is_blocked_ipv4_int(low32); // IPv4-mapped
        }
        if g[0] == 0x0064 && g[1] == 0xFF9B && g[2..6].iter().all(|&group| group == 0) {
            return is_blocked_ipv4_int(low32); // NAT64 well-known prefix
        }
        // IPv4-compatible (deprecated); low32 0 and 1 were handled above.
        leading_zeros(6) && is_blocked_ipv4_int(low32)
    }

    pub fn normalize_host(hostname: &str) -> String {
        hostname.trim_end_matches('.').to_ascii_lowercase()
    }

    pub fn is_blocked_host(host: &str) -> bool {
        if BLOCKED_HOSTNAMES.contains(&host)
            || BLOCKED_SUFFIXES.iter().any(|suffix| host.ends_with(suffix))
        {
            return true;
        }
        if ipv4_to_int(host).is_some_and(is_blocked_ipv4_int) {
            return true;
        }
        host.contains(':')
            && parse_ipv6_to_groups(host.trim_matches(['[', ']']))
                .is_some_and(|groups| is_blocked_ipv6_groups(&groups))
    }
}
