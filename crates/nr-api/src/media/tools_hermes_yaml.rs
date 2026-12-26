use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;
static MODEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^model:[ \t]*\r?\n((?:[ \t]+.*\r?\n?|[ \t]*\r?\n)*)").expect("regex")
});
static SCALAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^model:[ \t]*[^\r\n]*\r?\n?").expect("regex"));
static DELEGATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^delegation:[ \t]*\r?\n((?:[ \t]+.*\r?\n?|[ \t]*\r?\n)*)").expect("regex")
});
static AUX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^auxiliary:[ \t]*\r?\n((?:(?:[ \t]+.*\r?\n?)|(?:[ \t]*\r?\n))*)")
        .expect("regex")
});
static ROLES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^  ([A-Za-z0-9_]+):[ \t]*\r?\n((?:(?:[ \t]{4,}.*\r?\n?)|(?:[ \t]*\r?\n))*)")
        .expect("regex")
});
static LOCAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"localhost|127\.0\.0\.1|0\.0\.0\.0").expect("regex"));
static DISPLAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^display_name:[ \t]*["']?([^"'\r\n]+)["']?"#).expect("regex")
});
pub(super) const KEY_PLACEHOLDER: &str = "${OPENAI_API_KEY}";
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(in crate::media) struct Block {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}
fn field(body: &str, key: &str) -> Option<String> {
    let re = Regex::new(&format!(
        r#"(?m)^[ \t]+{}:[ \t]*["']?([^"'\r\n]+)["']?"#,
        regex::escape(key)
    ))
    .expect("regex");
    re.captures(body)?
        .get(1)
        .map(|v| v.as_str().trim().to_owned())
}
fn parse(regex: &Regex, yaml: &str) -> Option<Block> {
    let body = regex.captures(yaml)?.get(1)?.as_str();
    Some(Block {
        default: field(body, "default"),
        model: field(body, "model"),
        provider: field(body, "provider"),
        base_url: field(body, "base_url"),
        api_key: field(body, "api_key"),
    })
}
pub(in crate::media) fn parse_model(y: &str) -> Option<Block> {
    parse(&MODEL, y)
}
pub(super) fn parse_delegation(y: &str) -> Option<Block> {
    parse(&DELEGATION, y)
}
pub(super) fn parse_auxiliary(y: &str) -> Vec<(String, Block)> {
    let Some(body) = AUX.captures(y).and_then(|c| c.get(1)) else {
        return vec![];
    };
    ROLES
        .captures_iter(body.as_str())
        .filter_map(|c| {
            Some((c.get(1)?.as_str().into(), {
                let b = c.get(2)?.as_str();
                Block {
                    model: field(b, "model"),
                    provider: field(b, "provider"),
                    base_url: field(b, "base_url"),
                    ..Block::default()
                }
            }))
        })
        .collect()
}
pub(super) fn display_name(y: &str) -> Option<String> {
    DISPLAY
        .captures(y)?
        .get(1)
        .map(|v| v.as_str().trim().to_owned())
}
pub(super) fn build_model(m: &str, u: &str) -> String {
    format!(
        "model:\n  default: {m:?}\n  provider: \"custom\"\n  base_url: {u:?}\n  api_key: {KEY_PLACEHOLDER}\n"
    )
}
pub(super) fn build_delegation(m: &str, u: &str) -> String {
    format!(
        "delegation:\n  model: {m:?}\n  provider: \"custom\"\n  base_url: {u:?}\n  api_key: {KEY_PLACEHOLDER}\n"
    )
}
fn build_role(r: &str, m: &str, u: &str) -> String {
    format!(
        "  {r}:\n    provider: \"custom\"\n    model: {m:?}\n    base_url: {u:?}\n    api_key: {KEY_PLACEHOLDER}\n"
    )
}
pub(super) fn is_custom(p: Option<&str>) -> bool {
    p == Some("custom")
}
pub(in crate::media) fn is_local_config(p: Option<&str>, u: Option<&str>) -> bool {
    is_custom(p) && u.is_some_and(|v| LOCAL.is_match(v))
}
pub(super) fn upsert_model(y: &str, b: &str) -> String {
    if MODEL.is_match(y) {
        MODEL.replace(y, b).into_owned()
    } else if SCALAR.is_match(y) {
        SCALAR.replace(y, b).into_owned()
    } else if y.is_empty() {
        b.into()
    } else {
        format!("{b}\n{y}")
    }
}
pub(super) fn upsert_delegation(y: &str, b: &str) -> String {
    if DELEGATION.is_match(y) {
        DELEGATION.replace(y, b).into_owned()
    } else if y.is_empty() || y.ends_with('\n') {
        format!("{y}{b}")
    } else {
        format!("{y}\n{b}")
    }
}
pub(super) fn remove_delegation(y: &str) -> String {
    DELEGATION.replace(y, "").into_owned()
}
pub(super) fn remove_model(y: &str) -> String {
    let s = if MODEL.is_match(y) {
        MODEL.replace(y, "").into_owned()
    } else {
        SCALAR.replace(y, "").into_owned()
    };
    s.trim_start_matches('\n').into()
}
pub(super) fn upsert_env(y: &str, k: &str, v: &str) -> String {
    let re = Regex::new(&format!(r"(?m)^{}=.*$", regex::escape(k))).expect("regex");
    let line = format!("{k}={v}");
    if re.is_match(y) {
        re.replace(y, line).into_owned()
    } else if !y.is_empty() && !y.ends_with('\n') {
        format!("{y}\n{line}\n")
    } else {
        format!("{y}{line}\n")
    }
}
pub(super) fn upsert_auxiliary(y: &str, r: &str, b: &str) -> String {
    let re = Regex::new(&format!(
        r"(?m)^  {}:[ \t]*\r?\n(?:(?:[ \t]{{4,}}.*\r?\n?)|(?:[ \t]*\r?\n))*",
        regex::escape(r)
    ))
    .expect("regex");
    if let Some(c) = AUX.captures(y) {
        let body = c.get(1).expect("body").as_str();
        let updated = if re.is_match(body) {
            re.replace(body, b).into_owned()
        } else {
            format!("{body}{b}")
        };
        AUX.replace(y, format!("auxiliary:\n{updated}"))
            .into_owned()
    } else {
        format!(
            "{}{}auxiliary:\n{b}",
            y,
            if y.is_empty() || y.ends_with('\n') {
                ""
            } else {
                "\n"
            }
        )
    }
}
pub(super) fn remove_auxiliary(y: &str, r: &str) -> String {
    let Some(c) = AUX.captures(y) else {
        return y.into();
    };
    let body = c.get(1).expect("body").as_str();
    let re = Regex::new(&format!(
        r"(?m)^  {}:[ \t]*\r?\n(?:(?:[ \t]{{4,}}.*\r?\n?)|(?:[ \t]*\r?\n))*",
        regex::escape(r)
    ))
    .expect("regex");
    let updated = re.replace_all(body, "").into_owned();
    if updated.trim().is_empty() {
        AUX.replace(y, "").into_owned()
    } else {
        AUX.replace(y, format!("auxiliary:\n{updated}"))
            .into_owned()
    }
}
pub(super) fn upsert_selection(y: &str, r: &str, m: &str, u: &str) -> String {
    match r {
        "default" => upsert_model(y, &build_model(m, u)),
        "delegation" => upsert_delegation(y, &build_delegation(m, u)),
        _ => upsert_auxiliary(y, r, &build_role(r, m, u)),
    }
}
pub(super) fn refresh_custom(y: &str, u: &str) -> String {
    let mut out = y.to_owned();
    if let Some(b) = parse_delegation(&out)
        && let (Some(m), Some("custom")) = (b.model, b.provider.as_deref())
    {
        out = upsert_delegation(&out, &build_delegation(&m, u));
    }
    for (r, b) in parse_auxiliary(&out) {
        if let (Some(m), Some("custom")) = (b.model, b.provider.as_deref()) {
            out = upsert_auxiliary(&out, &r, &build_role(&r, &m, u));
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replaces_model_sentinel_preserving_neighbor() {
        let y = upsert_model(
            "model: \"\"\ntelemetry: false\n",
            &build_model("p/m", "http://127.0.0.1/v1"),
        );
        assert_eq!(y.matches("model:").count(), 1);
        assert!(y.contains("telemetry: false"));
    }
    #[test]
    fn env_update_preserves_other_values() {
        assert_eq!(
            upsert_env("BOT=keep\nOPENAI_API_KEY=old\n", "OPENAI_API_KEY", "new"),
            "BOT=keep\nOPENAI_API_KEY=new\n"
        );
    }
}
#[cfg(test)]
#[path = "tools_hermes_yaml_ports.rs"]
mod ports;
