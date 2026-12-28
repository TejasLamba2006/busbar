use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Fixture {
    #[serde(rename = "safeStorage")]
    pub safe_storage: SafeStorage,
}

#[derive(Deserialize)]
pub(super) struct SafeStorage {
    pub plaintext: String,
    pub password: String,
    pub wrapped: String,
}
