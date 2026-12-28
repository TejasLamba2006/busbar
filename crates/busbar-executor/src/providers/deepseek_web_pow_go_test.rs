use super::hash_v1;

// go: internal/proxy/executor/deepseek_web_pow_test.go::TestDeepSeekHashV1IsNotFIPS202
#[test]
fn deepseek_hash_v1_is_not_fips202() {
    let digest = hash_v1(b"vector_42_0");
    assert_ne!(
        hex::encode(digest),
        "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26"
    );
}
