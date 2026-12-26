//! P-256 DPoP keys and proofs for Google AI plan sign-in (Go `proxy/oauth/dpop.go`).

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use rand::RngCore;
use serde_json::{Value, json};

/// Settings field that carries the JWK in `providerSpecificData`.
pub(crate) const PSD_FIELD: &str = "dpopJwk";
const COORD_BYTES: usize = 32;

pub(crate) struct DpopKey {
    key: SigningKey,
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn coord(encoded: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(encoded)
        .ok()
        .filter(|raw| raw.len() == COORD_BYTES)
}

impl DpopKey {
    pub(crate) fn generate() -> Self {
        loop {
            let mut scalar = [0u8; COORD_BYTES];
            rand::rng().fill_bytes(&mut scalar);
            if let Ok(key) = SigningKey::from_bytes((&scalar).into()) {
                return Self { key };
            }
        }
    }

    /// Reads the JWK string stored under [`PSD_FIELD`]; the public coordinates must match `d`.
    pub(crate) fn from_psd_json(raw: &str) -> Option<Self> {
        if raw.trim().is_empty() {
            return None;
        }
        let jwk: Value = serde_json::from_str(raw).ok()?;
        let text = |key: &str| jwk.get(key).and_then(Value::as_str).unwrap_or_default();
        if text("kty") != "EC" || text("crv") != "P-256" {
            return None;
        }
        let (x, y, d) = (coord(text("x"))?, coord(text("y"))?, coord(text("d"))?);
        let key = SigningKey::from_bytes(d.as_slice().into()).ok()?;
        let point = key.verifying_key().to_encoded_point(false);
        (point.x()?.as_slice() == x.as_slice() && point.y()?.as_slice() == y.as_slice())
            .then_some(Self { key })
    }

    fn xy(&self) -> (Vec<u8>, Vec<u8>) {
        let point = self.key.verifying_key().to_encoded_point(false);
        (
            point.x().map(|x| x.to_vec()).unwrap_or_default(),
            point.y().map(|y| y.to_vec()).unwrap_or_default(),
        )
    }

    /// The private JWK as a JSON string, the shape the connection stores.
    pub(crate) fn psd_json(&self) -> String {
        let (x, y) = self.xy();
        json!({
            "kty": "EC", "crv": "P-256",
            "x": b64(&x), "y": b64(&y), "d": b64(&self.key.to_bytes()),
        })
        .to_string()
    }

    /// Signs a DPoP proof JWT (ES256, raw R||S) for a POST to `url`.
    pub(crate) fn proof(&self, url: &str, jti: &str, iat: i64, nonce: &str) -> String {
        let htu = url.split('?').next().unwrap_or(url);
        let (x, y) = self.xy();
        let header = json!({
            "typ": "dpop+jwt", "alg": "ES256",
            "jwk": {"kty": "EC", "crv": "P-256", "x": b64(&x), "y": b64(&y)},
        });
        let mut claims = json!({"jti": jti, "htm": "POST", "htu": htu, "iat": iat});
        if !nonce.is_empty() {
            claims["nonce"] = json!(nonce);
        }
        let input = format!("{}.{}", b64(header.to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        let signature: Signature = self.key.sign(input.as_bytes());
        format!("{input}.{}", b64(&signature.to_bytes()))
    }
}

pub(crate) fn random_jti() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    b64(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{VerifyingKey, signature::Verifier};

    #[test]
    fn key_round_trips_through_psd_and_proofs_verify() {
        let key = DpopKey::generate();
        let restored = DpopKey::from_psd_json(&key.psd_json()).expect("restore");
        let proof = restored.proof("https://example.test/token?x=1", "jti-1", 1_700_000_000, "n1");
        let parts: Vec<&str> = proof.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["htu"], "https://example.test/token");
        assert_eq!(claims["nonce"], "n1");
        let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
        let public: &VerifyingKey = key.key.verifying_key();
        public
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .expect("proof verifies against the original key");
    }

    #[test]
    fn mismatched_public_coordinates_are_rejected() {
        let a: Value = serde_json::from_str(&DpopKey::generate().psd_json()).unwrap();
        let b: Value = serde_json::from_str(&DpopKey::generate().psd_json()).unwrap();
        let mut forged = a.clone();
        forged["x"] = b["x"].clone();
        assert!(DpopKey::from_psd_json(&forged.to_string()).is_none());
        assert!(DpopKey::from_psd_json("").is_none());
    }
}

#[cfg(test)]
#[path = "dpop_go_tests.rs"]
mod go_tests;
