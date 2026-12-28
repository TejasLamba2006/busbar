use chrono::{TimeZone, Utc};
use busbar_db::{
    Db,
    repo::{Obj, ProviderLimits, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("provider-limits.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn seed_node(repo: &Repo, id: &str, name: &str) {
    repo.create_provider_node(id, Some("openai-compatible"), Some(name), &Obj::new())
        .expect("create provider node");
}

#[test]
// go: internal/db/provider_limits_test.go::TestProviderLimitColumnsExistAfterBootstrap
fn test_provider_limit_columns_exist_after_bootstrap() {
    let (_dir, repo) = setup();
    for column in [
        "rpmLimit",
        "tpmLimit",
        "concurrencyLimit",
        "tokenQuota",
        "queueTimeoutMs",
        "upstreamTimeoutMs",
        "quotaResetId",
        "contractExpiresAt",
    ] {
        let count: i64 = repo
            .db()
            .with(|conn| {
                conn.query_row(
                    "SELECT COUNT(1) FROM pragma_table_info('providerNodes') WHERE name=?",
                    [column],
                    |row| row.get(0),
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
            })
            .expect("inspect provider node column");
        assert_eq!(count, 1, "providerNodes.{column} missing");
    }
    let count: i64 = repo.db().with(|conn| conn.query_row("SELECT COUNT(1) FROM sqlite_master WHERE type='table' AND name='providerLedgerCarryover'", [], |row| row.get(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("inspect carryover table");
    assert_eq!(count, 1);
}

#[test]
// go: internal/db/provider_limits_test.go::TestProviderLimits_RoundTrip
fn test_provider_limits_round_trip() {
    let (_dir, repo) = setup();
    seed_node(&repo, "node-nara", "Nara AI");
    let want = ProviderLimits {
        rpm: 60,
        tpm: 90_000,
        concurrency: 4,
        queue_timeout_ms: 15_000,
        token_quota: 5_000_000,
        contract_expires_at: "2027-01-31T00:00:00Z".into(),
        ..Default::default()
    };
    repo.set_provider_limits("node-nara", &want)
        .expect("set limits");
    assert_eq!(
        repo.get_provider_limits("node-nara").expect("get limits"),
        want
    );
}

#[test]
// go: internal/db/provider_limits_test.go::TestGetProviderLimits_UnknownNodeIsUnlimited
fn test_get_provider_limits_unknown_node_is_unlimited() {
    let (_dir, repo) = setup();
    assert_eq!(
        repo.get_provider_limits("node-missing")
            .expect("get unknown node"),
        ProviderLimits::default()
    );
}

#[test]
// go: internal/db/provider_limits_test.go::TestListProviderLimits_CoversEveryNode
fn test_list_provider_limits_covers_every_node() {
    let (_dir, repo) = setup();
    seed_node(&repo, "node-nara", "Nara AI");
    seed_node(&repo, "node-kopi", "Kopi AI");
    repo.set_provider_limits(
        "node-kopi",
        &ProviderLimits {
            rpm: 10,
            ..Default::default()
        },
    )
    .expect("set limits");
    let all = repo.list_provider_limits().expect("list provider limits");
    assert_eq!(all.len(), 2);
    assert_eq!(all["node-kopi"].rpm, 10);
    assert_eq!(all["node-nara"], ProviderLimits::default());
}

#[test]
// go: internal/db/provider_limits_test.go::TestProviderLimits_UpstreamTimeoutRoundTrip
fn test_provider_limits_upstream_timeout_round_trip() {
    let (_dir, repo) = setup();
    seed_node(&repo, "node-nara", "Nara AI");
    repo.set_provider_limits(
        "node-nara",
        &ProviderLimits {
            upstream_timeout_ms: 30_000,
            ..Default::default()
        },
    )
    .expect("set timeout");
    assert_eq!(
        repo.get_provider_limits("node-nara")
            .expect("get timeout")
            .upstream_timeout_ms,
        30_000
    );
    repo.set_provider_limits(
        "node-nara",
        &ProviderLimits {
            rpm: 5,
            ..Default::default()
        },
    )
    .expect("clear timeout");
    assert_eq!(
        repo.get_provider_limits("node-nara")
            .expect("get cleared timeout")
            .upstream_timeout_ms,
        0
    );
}

#[test]
// go: internal/db/provider_limits_test.go::TestSetProviderLimits_RejectsNegativeCounts
fn test_set_provider_limits_rejects_negative_counts() {
    let cases = [
        (
            "rpm",
            ProviderLimits {
                rpm: -1,
                ..Default::default()
            },
        ),
        (
            "tpm",
            ProviderLimits {
                tpm: -1,
                ..Default::default()
            },
        ),
        (
            "concurrency",
            ProviderLimits {
                concurrency: -1,
                ..Default::default()
            },
        ),
        (
            "token quota",
            ProviderLimits {
                token_quota: -1,
                ..Default::default()
            },
        ),
        (
            "queue timeout",
            ProviderLimits {
                queue_timeout_ms: -1,
                ..Default::default()
            },
        ),
        (
            "upstream timeout",
            ProviderLimits {
                upstream_timeout_ms: -1,
                ..Default::default()
            },
        ),
    ];
    for (name, limits) in cases {
        let (_dir, repo) = setup();
        seed_node(&repo, "node-nara", "Nara AI");
        assert!(
            repo.set_provider_limits("node-nara", &limits).is_err(),
            "{name}"
        );
        assert_eq!(
            repo.get_provider_limits("node-nara")
                .expect("read after refused write"),
            ProviderLimits::default(),
            "{name}"
        );
    }
}

#[test]
// go: internal/db/provider_limits_test.go::TestSetProviderLimits_AcceptsZeroAsUnlimited
fn test_set_provider_limits_accepts_zero_as_unlimited() {
    let (_dir, repo) = setup();
    seed_node(&repo, "node-nara", "Nara AI");
    repo.set_provider_limits(
        "node-nara",
        &ProviderLimits {
            rpm: 60,
            tpm: 90_000,
            concurrency: 4,
            token_quota: 5_000_000,
            queue_timeout_ms: 15_000,
            ..Default::default()
        },
    )
    .expect("seed limits");
    repo.set_provider_limits("node-nara", &ProviderLimits::default())
        .expect("clear limits");
    assert_eq!(
        repo.get_provider_limits("node-nara").expect("read limits"),
        ProviderLimits::default()
    );
}

#[test]
// go: internal/db/provider_limits_test.go::TestSetProviderLimits_NormalisesContractExpiry
fn test_set_provider_limits_normalises_contract_expiry() {
    let cases = [
        (
            "utc passes through",
            "2027-01-31T00:00:00Z",
            Some("2027-01-31T00:00:00Z"),
        ),
        (
            "offset is converted to utc",
            "2027-01-31T07:00:00+07:00",
            Some("2027-01-31T00:00:00Z"),
        ),
        ("empty means no expiry", "", Some("")),
        ("unparseable is refused", "31-01-2027", None),
    ];
    for (name, input, expected) in cases {
        let (_dir, repo) = setup();
        seed_node(&repo, "node-nara", "Nara AI");
        let result = repo.set_provider_limits(
            "node-nara",
            &ProviderLimits {
                contract_expires_at: input.into(),
                ..Default::default()
            },
        );
        match expected {
            Some(want) => {
                result.unwrap_or_else(|error| panic!("{name}: {error}"));
                assert_eq!(
                    repo.get_provider_limits("node-nara")
                        .expect("read limits")
                        .contract_expires_at,
                    want,
                    "{name}"
                );
            }
            None => assert!(result.is_err(), "{name}"),
        }
    }
}

#[test]
// go: internal/db/provider_limits_test.go::TestSetProviderLimits_UnknownNode
fn test_set_provider_limits_unknown_node() {
    let (_dir, repo) = setup();
    let error = repo
        .set_provider_limits(
            "node-missing",
            &ProviderLimits {
                rpm: 5,
                ..Default::default()
            },
        )
        .expect_err("unknown node rejected");
    assert!(
        error.to_string().contains("no such provider node"),
        "{error}"
    );
}

#[test]
// go: internal/db/provider_limits_test.go::TestSetProviderLimits_DoesNotMoveTheQuotaResetMark
fn test_set_provider_limits_does_not_move_the_quota_reset_mark() {
    let (_dir, repo) = setup();
    seed_node(&repo, "node-nara", "Nara AI");
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE providerNodes SET quotaResetId=1 WHERE id='node-nara'",
                [],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("seed quota mark");
    repo.set_provider_limits(
        "node-nara",
        &ProviderLimits {
            token_quota: 1_000,
            quota_reset_id: 1,
            ..Default::default()
        },
    )
    .expect("save policy");
    let mark = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT quotaResetId FROM providerNodes WHERE id='node-nara'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read quota mark");
    assert_eq!(mark, 1);
}

#[test]
// go: internal/db/provider_limits_test.go::TestProviderLimits_Expired
fn test_provider_limits_expired() {
    let now = Utc.with_ymd_and_hms(2027, 1, 15, 12, 0, 0).unwrap();
    for (name, expires_at, expected) in [
        ("no expiry", "", false),
        ("future contract", "2027-02-01T00:00:00Z", false),
        ("past contract", "2027-01-01T00:00:00Z", true),
        (
            "the exact moment counts as not yet expired",
            "2027-01-15T12:00:00Z",
            false,
        ),
        ("unparseable reads as no expiry", "soon", false),
    ] {
        assert_eq!(
            ProviderLimits {
                contract_expires_at: expires_at.into(),
                ..Default::default()
            }
            .expired(now),
            expected,
            "{name}"
        );
    }
}
