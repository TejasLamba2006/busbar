use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Minimum ratio for diagnosing phantom savings.
pub const DEFAULT_MIN_SHRINK_RATIO: f64 = 0.05;
/// Standard phantom-savings diagnostic.
pub const PHANTOM_WARNING: &str = "reported token delta, but messages and outbound JSON shrank <5%";
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadroomStats {
    pub tokens_saved: i64,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadroomSizes {
    pub original_messages_bytes: usize,
    pub compressed_messages_bytes: usize,
    pub original_body_bytes: usize,
    pub compressed_body_bytes: usize,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct HeadroomDiagnostics {
    pub sizes: HeadroomSizes,
}
/// Tests whether positive reported savings lack corresponding byte shrinkage.
pub fn is_phantom_savings(
    stats: Option<&HeadroomStats>,
    diagnostics: Option<&HeadroomDiagnostics>,
    ratio: f64,
) -> bool {
    let Some(stats) = stats else { return false };
    let Some(diagnostics) = diagnostics else {
        return false;
    };
    let sizes = diagnostics.sizes;
    stats.tokens_saved > 0
        && sizes.original_messages_bytes > 0
        && sizes.compressed_messages_bytes > 0
        && sizes.original_body_bytes > 0
        && sizes.compressed_body_bytes > 0
        && ((sizes.original_messages_bytes as f64 - sizes.compressed_messages_bytes as f64)
            / sizes.original_messages_bytes as f64)
            < ratio
        && ((sizes.original_body_bytes as f64 - sizes.compressed_body_bytes as f64)
            / sizes.original_body_bytes as f64)
            < ratio
}
/// Formats size diagnostics for logs.
pub fn format_size_log(diagnostics: Option<&HeadroomDiagnostics>) -> String {
    let Some(diagnostics) = diagnostics else {
        return "".into();
    };
    let sizes = diagnostics.sizes;
    format!(
        "messages {} -> {} bytes; body {} -> {} bytes",
        sizes.original_messages_bytes,
        sizes.compressed_messages_bytes,
        sizes.original_body_bytes,
        sizes.compressed_body_bytes,
    )
}
/// Formats the phantom-savings warning line.
pub fn format_phantom_warning(diagnostics: Option<&HeadroomDiagnostics>) -> String {
    match diagnostics {
        Some(diagnostics) => format!("{PHANTOM_WARNING} ({})", format_size_log(Some(diagnostics))),
        None => PHANTOM_WARNING.into(),
    }
}

/// Result compatible with the built-in `/v1/compress` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuiltinCompressResult {
    pub messages: Vec<Value>,
    pub tokens_saved: usize,
    pub compressed: bool,
}
/// Runs RTK over messages using the built-in compression behavior.
pub fn compress_messages(
    messages: &[Value],
    config: &super::RTKConfig,
) -> Option<BuiltinCompressResult> {
    let mut body = serde_json::json!({"messages": messages});
    let report = super::apply(&mut body, config);
    if !report.changed {
        return None;
    }
    let compressed_messages = body.get("messages")?.as_array()?.clone();
    let message_tokens = |messages: &[Value]| {
        let body = serde_json::json!({"messages": messages});
        super::estimate_tokens(
            serde_json::to_vec(&body)
                .expect("Value serialization cannot fail")
                .as_slice(),
        )
    };
    let tokens_saved =
        message_tokens(messages).saturating_sub(message_tokens(&compressed_messages));
    Some(BuiltinCompressResult {
        messages: compressed_messages,
        tokens_saved,
        compressed: true,
    })
}

#[cfg(test)]
mod phantom_tests {
    use super::*;

    #[test]
    fn detects_only_positive_savings_below_the_joint_shrink_floor() {
        let stats = HeadroomStats { tokens_saved: 10 };
        let diagnostics = HeadroomDiagnostics {
            sizes: HeadroomSizes {
                original_messages_bytes: 1000,
                compressed_messages_bytes: 990,
                original_body_bytes: 2000,
                compressed_body_bytes: 1990,
            },
        };
        assert!(is_phantom_savings(
            Some(&stats),
            Some(&diagnostics),
            DEFAULT_MIN_SHRINK_RATIO
        ));
        let significant = HeadroomDiagnostics {
            sizes: HeadroomSizes {
                original_messages_bytes: 1000,
                compressed_messages_bytes: 940,
                original_body_bytes: 2000,
                compressed_body_bytes: 1900,
            },
        };
        assert!(!is_phantom_savings(
            Some(&stats),
            Some(&significant),
            DEFAULT_MIN_SHRINK_RATIO
        ));
        let no_savings = HeadroomStats { tokens_saved: 0 };
        assert!(!is_phantom_savings(
            Some(&no_savings),
            Some(&diagnostics),
            DEFAULT_MIN_SHRINK_RATIO
        ));
        assert_eq!(format_phantom_warning(None), PHANTOM_WARNING);
    }
}
