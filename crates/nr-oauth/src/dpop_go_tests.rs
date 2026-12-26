//! Go `internal/proxy/oauth/dpop_test.go`.

use super::*;
use p256::ecdsa::{VerifyingKey, signature::Verifier};

/// Go `DPoPKey.VerifyProof`.
fn verify(key: &DpopKey, proof: &str) -> Result<(), String> {
    let parts: Vec<&str> = proof.split('.').collect();
    if parts.len() != 3 {
        return Err(format!("dpop proof has {} segments, want 3", parts.len()));
    }
    let raw = URL_SAFE_NO_PAD.decode(parts[2]).map_err(|error| error.to_string())?;
    let signature = Signature::from_slice(&raw).map_err(|_| "not a 64-byte R||S value".to_owned())?;
    let public: &VerifyingKey = key.key.verifying_key();
    public
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
        .map_err(|_| "dpop proof signature does not verify".to_owned())
}

fn segment(proof: &str, index: usize) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(proof.split('.').nth(index).unwrap()).unwrap()
}

// The proof's contract (RFC 9449 §4.2): header, claims and signature each carry exactly what a
// token endpoint checks.
// go: internal/proxy/oauth/dpop_test.go::TestGoogleAiPlanDPoPProofShape
#[test]
fn proof_carries_what_a_token_endpoint_checks() {
    let key = DpopKey::generate();
    const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
    let proof = key.proof(TOKEN_URL, "jti-123", 1_700_000_000, "server-nonce");
    assert_eq!(proof.split('.').count(), 3, "proof {proof:?}");

    let header: Value = serde_json::from_slice(&segment(&proof, 0)).unwrap();
    assert_eq!((header["typ"].as_str(), header["alg"].as_str()), (Some("dpop+jwt"), Some("ES256")));
    let jwk = &header["jwk"];
    assert_eq!((jwk["kty"].as_str(), jwk["crv"].as_str()), (Some("EC"), Some("P-256")));
    assert!(jwk["x"].as_str().is_some_and(|x| !x.is_empty()) && jwk["y"].as_str().is_some_and(|y| !y.is_empty()));
    // The private member must never ride the wire: servers reject it.
    assert!(jwk.get("d").is_none(), "header jwk carries the private d member: {jwk}");

    let claims: Value = serde_json::from_slice(&segment(&proof, 1)).unwrap();
    assert_eq!(claims["jti"], "jti-123");
    assert_eq!(claims["htm"], "POST");
    assert_eq!(claims["htu"], TOKEN_URL);
    assert_eq!(claims["iat"], 1_700_000_000);
    assert_eq!(claims["nonce"], "server-nonce");

    assert_eq!(segment(&proof, 2).len(), 64, "the 64-byte R||S JOSE form");
    verify(&key, &proof).expect("the proof verifies against its own key");

    // htu keeps the origin and path only: a proof is bound to the endpoint.
    let query_proof = key.proof(&format!("{TOKEN_URL}?alt=json"), "jti", 1, "");
    let query_claims = String::from_utf8(segment(&query_proof, 1)).unwrap();
    assert!(query_claims.contains(&format!(r#""htu":"{TOKEN_URL}""#)), "htu must drop the query string: {query_claims}");
    assert!(!query_claims.contains("alt=json"), "htu must drop the query string: {query_claims}");
    // A nonce-less proof omits the member rather than sending an empty one.
    assert!(!query_claims.contains("nonce"), "a proof without a nonce must omit the member: {query_claims}");
}

// The stored key is the key that signs the next redeem: the JWK round-trips through
// providerSpecificData unchanged.
// go: internal/proxy/oauth/dpop_test.go::TestGoogleAiPlanDPoPKeySurvivesTheConnectionBlob
#[test]
fn stored_key_survives_the_connection_blob() {
    let key = DpopKey::generate();
    let jwk = key.psd_json();
    assert!(!jwk.is_empty(), "psd_json returned no dpopJwk");
    let reloaded = DpopKey::from_psd_json(&jwk).unwrap_or_else(|| panic!("stored JWK did not reload: {jwk}"));
    let proof = reloaded.proof("https://oauth2.googleapis.com/token", "jti-rt", 1, "nonce-rt");
    // The original key's public half verifies the reloaded key's proof.
    verify(&key, &proof).expect("the reloaded key signed a proof the original key rejects");
}

// The blobs a connection can actually carry (absent, hand-edited, from a build that never minted
// one) each report "no key" instead of signing an unusable proof.
// go: internal/proxy/oauth/dpop_test.go::TestGoogleAiPlanDPoPKeyRejectsUnusableBlobs
#[test]
fn unusable_blobs_report_no_key() {
    let good = DpopKey::generate().psd_json();
    for (name, blob) in [
        ("empty", String::new()),
        ("not json", "not-a-jwk".to_owned()),
        ("wrong kty", good.replacen(r#""kty":"EC""#, r#""kty":"RSA""#, 1)),
        ("wrong crv", good.replacen(r#""crv":"P-256""#, r#""crv":"P-384""#, 1)),
        ("no private", good.replacen(r#""d":""#, r#""D":""#, 1)),
        ("short coord", good.replacen(r#""x":""#, r#""x":"AAAA"#, 1)),
    ] {
        assert!(DpopKey::from_psd_json(&blob).is_none(), "{name}: accepted an unusable key");
    }
    // An absent member is how a connection created before DPoP existed reports itself.
    let absent = serde_json::Map::new();
    assert!(absent.get(PSD_FIELD).and_then(Value::as_str).and_then(DpopKey::from_psd_json).is_none());
}

// The two digests the flow derives: the exchange jti and the OIDC nonce.
// go: internal/proxy/oauth/dpop_test.go::TestGoogleAiPlanSha256Base64Url
#[test]
fn sha256_base64url_digests() {
    use crate::flows::pkce_core::sha256_base64;
    // sha256("") in unpadded base64url.
    assert_eq!(sha256_base64(""), "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU");
    let digest = sha256_base64("abc");
    assert!(
        digest.len() == 43 && !digest.contains(['+', '/', '=']),
        "sha256_base64(\"abc\") = {digest:?}, want 43 unpadded base64url chars"
    );
}
