/// Fixed bytes every secret detector requires: a provider's key prefix, or a
/// label naming a credential field. A payload whose lowercased wire bytes contain
/// none of them cannot produce a secrets-policy finding, so a caller holding the
/// bytes can skip the decode and the recursive walk entirely.
///
/// An over-approximation by design: a false positive only costs the walk. The
/// failure that matters is a false negative, which the sample test keeps from
/// drifting.
const SECRET_GATE_LITERALS: &[&str] = &[
    // Provider key prefixes: openai / anthropic / openrouter sk-, google,
    // hugging face, github, slack, aws.
    "sk-",
    "aiza",
    "hf_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "xoxb-",
    "xoxa-",
    "xoxp-",
    "xoxr-",
    "akia",
    "asia",
    // Scheme and labels the bearer/labelled detectors carry.
    "bearer",
    "password",
    "passwd",
    "secret",
    "pi_key",
    "pikey",
    "pi-key",
    "access_key",
    "access-key",
    "accesskey",
    "access_token",
    "access-token",
    "accesstoken",
    "auth_token",
    "auth-token",
    "authtoken",
    "refresh_token",
    "refresh-token",
    "refreshtoken",
    "private_token",
    "private-token",
    "privatetoken",
];

/// Whether `raw` may carry text the secrets policy would match. Never false on
/// bytes the secrets detectors would match; may be true on bytes they would not.
pub fn has_secret_shape(raw: &[u8]) -> bool {
    SECRET_GATE_LITERALS.iter().any(|lit| {
        let lit = lit.as_bytes();
        raw.windows(lit.len()).any(|w| w.eq_ignore_ascii_case(lit))
    })
}
