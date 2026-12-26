mod createresponse;
mod executor;
mod live;
#[cfg(test)]
pub(crate) use stream::test_event;
#[cfg(test)]
#[path = "kiro_go_test.rs"]
mod go_tests;
pub(crate) mod normalize;
pub(crate) mod request;
mod stream;

pub const IDE_VERSION: &str = "1.4.154";
const AWS_REGIONS: &[&str] = &["us-east-1", "eu-central-1"];
const RUNTIME_REGIONS: &[&str] = &["us-east-1", "eu-central-1"];
const DEFAULT_PROFILE_ARN_BUILDER: &str =
    "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
const DEFAULT_PROFILE_ARN_SOCIAL: &str =
    "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";

pub struct KiroExecutor;

/// Go `kiroidentity.Headers`: the `(user-agent, x-amz-user-agent)` pair a non-inference caller
/// (the live catalogue) presents, so every Kiro path shares one client identity.
pub fn kiro_identity_headers(seed: &str, client: &str) -> (String, String) {
    request::identity_headers(seed, client)
}

/// Go `kiroidentity.MachineID`: the sha256 of the account seed the identity ends in.
pub fn kiro_machine_id(seed: &str) -> String {
    request::machine_id_from_seed(seed)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[derive(Clone)]
pub(super) struct ToolCall {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) arguments: String,
    pub(super) index: usize,
}
