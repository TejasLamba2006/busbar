//! Go `proxy_rotation_test.go`, `proxy_rotation_keys_test.go`, `proxy_pool_alias_test.go`,
//! `proxy_pool_rotation_concurrency_test.go` and `noauth_proxy_test.go`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use busbar_chat::connections::{SelectCtx, conn_rotation_strategy};
use busbar_chat::egress::{describe_egress, resolve_call_egress, resolve_egress_with};
use busbar_chat::conn_data::ConnectionData;
use busbar_chat::proxy_pool::{
    NoUsablePool, ProxyWalk, WalkTarget, advance_pool_cursor_past, advance_walk_target,
    apply_provider_proxy_pool, reset_pool_rotation_cursor,
    resolve_provider_proxy_pool, resolve_provider_proxy_pool_id, rotated_active_proxy_pool_within,
};
use busbar_db::repo::{RequestMemo, is_proxy_pool_rotation};
use serde_json::json;

use crate::common::{Fixture, fixture};
use crate::{insert_pool, insert_pools, serial};

fn settings_of(f: &Fixture) -> Option<busbar_db::settings::SettingsData> {
    f.repo.settings_for_request(&RequestMemo::new()).map(|settings| (*settings).clone())
}

fn none() -> HashSet<String> {
    HashSet::new()
}

fn excluded(ids: &[&String]) -> HashSet<String> {
    ids.iter().map(|id| (*id).clone()).collect()
}

fn rotation_fixture(settings: &str, pools: usize) -> (Fixture, Vec<String>) {
    let f = fixture();
    f.raw_settings(settings);
    let ids = insert_pools(&f, pools);
    (f, ids)
}

/// "Random" and "round-robin" on one account are stored as a marker in place of the pool id.
#[test]
fn a_connection_that_rotates_leaves_through_the_active_pools() {
    let _guard = serial();
    reset_pool_rotation_cursor("freepi");
    let (f, ids) = rotation_fixture("{}", 2);
    for marker in ["__rotate_rr__", "__rotate_random__"] {
        let stored = json!({"providerSpecificData": {"proxyPoolId": marker}}).to_string();
        let mut seen = HashSet::new();
        for _ in 0..40 {
            let egress = resolve_call_egress(&f.repo, "freepi", &stored, "").expect(marker);
            assert!(ids.contains(&egress.pool_id), "{marker}: {:?}", egress.pool_id);
            seen.insert(egress.pool_id);
        }
        assert_eq!(seen.len(), 2, "{marker} must use every active pool");
    }
}

#[test]
fn a_connection_that_rotates_uses_a_vercel_relay_only_as_the_last_pool() {
    let _guard = serial();
    reset_pool_rotation_cursor("freepi");
    let (f, ids) = rotation_fixture("{}", 1);
    let relay = json!({"name": "relay", "proxyUrl": "https://r.vercel.app", "type": "vercel"});
    insert_pool(&f, "relay", &relay.to_string(), true, "2020-01-01T00:00:00Z");
    for marker in ["__rotate_rr__", "__rotate_random__"] {
        for _ in 0..20 {
            let mut data = ConnectionData { proxy_pool_id: marker.into(), ..ConnectionData::default() };
            apply_provider_proxy_pool(&mut data, &f.repo, None, "freepi", &none());
            assert_eq!(data.proxy_pool_id, ids[0], "{marker}");
        }
        let mut data = ConnectionData { proxy_pool_id: marker.into(), ..ConnectionData::default() };
        apply_provider_proxy_pool(&mut data, &f.repo, None, "freepi", &excluded(&[&ids[0]]));
        assert_eq!(data.proxy_pool_id, "relay", "{marker}");
    }
}

#[test]
fn a_connection_that_rotates_is_refused_without_an_active_pool() {
    let f = fixture();
    let stored = json!({"providerSpecificData": {"proxyPoolId": "__rotate_random__"}}).to_string();
    let error = resolve_call_egress(&f.repo, "freepi", &stored, "")
        .expect_err("going direct would publish the host's IP");
    assert!(error.to_string().contains("no active pool is left"), "{error}");
}

#[test]
fn a_connection_that_rotates_moves_on_when_its_pool_fails() {
    let _guard = serial();
    reset_pool_rotation_cursor("freepi");
    let (f, ids) = rotation_fixture("{}", 2);
    let mut data = ConnectionData {
        proxy_pool_id: "__rotate_rr__".into(),
        ..ConnectionData::default()
    };
    apply_provider_proxy_pool(&mut data, &f.repo, None, "freepi", &none());
    let first = data.proxy_pool_id.clone();
    let walk = ProxyWalk::default();
    walk.begin_connection("conn", &first);
    resolve_egress_with(&f.repo, &data, "", Some(&walk)).expect("first egress");
    let pool = f.repo.get_proxy_pool(&first).expect("read pool").expect("pool");
    let mut pools = HashMap::new();
    let next = advance_walk_target(
        &f.repo, &walk, "freepi", &pool, data.proxy_rotate, None, &mut pools,
    );
    let Some(WalkTarget::Pool(next)) = next else {
        panic!("the failed pool must be followed by the other active one");
    };
    assert!(ids.contains(&next.id) && next.id != first, "{:?} after {first:?}", next.id);
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestResolveProviderProxyPoolID_RotatesAcrossActivePools
#[test]
fn rotates_across_active_pools() {
    let _guard = serial();
    reset_pool_rotation_cursor("opencode");
    let f = fixture();
    let ids = insert_pools(&f, 3);
    let off = &ids[2];
    let data = json!({"name": "vercel-relay", "proxyUrl": "http://172.17.0.1:8001", "type": "http"});
    f.repo
        .update_proxy_pool(off, data.as_object().expect("object"), Some(false))
        .expect("deactivate pool");
    f.raw_settings(r#"{"providerStrategies": {"opencode": {"rotateStrategy": "round-robin"}}}"#);
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut previous = String::new();
    for call in 0..4 {
        let got = resolve_provider_proxy_pool(&f.repo, "opencode");
        assert!(
            got == ids[0] || got == ids[1],
            "call {call}: got {got:?}, want one of the two active pools"
        );
        assert_ne!(got, previous, "call {call}: round-robin repeated {got:?}, want alternation");
        previous.clone_from(&got);
        *seen.entry(got).or_default() += 1;
    }
    assert_eq!(seen.len(), 2, "want both active pools used, got {seen:?}");
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestResolveProviderProxyPoolID_RandomStaysInActiveSet
#[test]
fn random_stays_in_the_active_set() {
    let _guard = serial();
    let (f, ids) = rotation_fixture(
        r#"{"providerStrategies": {"opencode": {"rotateStrategy": "random"}}}"#,
        2,
    );
    for call in 0..20 {
        let got = resolve_provider_proxy_pool(&f.repo, "opencode");
        assert!(ids.contains(&got), "call {call}: got {got:?}, want one of {ids:?}");
    }
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestResolveProviderProxyPoolID_FallbackStrategyIsNotPoolRotation
#[test]
fn fallback_strategy_is_not_pool_rotation() {
    let _guard = serial();
    let (f, _) = rotation_fixture(
        r#"{"providerStrategies": {"deepseek": {"fallbackStrategy": "round-robin", "stickyRoundRobinLimit": 1}}}"#,
        1,
    );
    assert_eq!(
        resolve_provider_proxy_pool(&f.repo, "deepseek"),
        "",
        "fallbackStrategy must not trigger pool rotation"
    );
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestResolveProviderProxyPoolID_SinglePoolUnaffected
#[test]
fn a_single_pool_is_unaffected() {
    let f = fixture();
    f.raw_settings(r#"{"providerStrategies": {"opencode": {"proxyPoolId": "pool-single"}}}"#);
    for call in 0..3 {
        assert_eq!(
            resolve_provider_proxy_pool(&f.repo, "opencode"),
            "pool-single",
            "call {call}"
        );
    }
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestResolveEgress_HTTPPoolIsNotDirect
#[test]
fn an_http_pool_is_not_direct() {
    let data = ConnectionData {
        proxy_pool_id: "589e8c9bc9a3d77677894c03bddbef6a".into(),
        resolved_proxy_pool: "warp".into(),
        ..ConnectionData::default()
    };
    let egress = describe_egress(Some(&data), "");
    assert_eq!(egress.kind, "http");
    assert_eq!(egress.log_value(), "warp");
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestResolveProviderProxyPoolID_NeverSelectsExcludedPool
#[test]
fn never_selects_an_excluded_pool() {
    let _guard = serial();
    reset_pool_rotation_cursor("opencode");
    let (f, ids) = rotation_fixture(
        r#"{"providerStrategies":{"opencode":{"rotateStrategy":"round-robin"}}}"#,
        2,
    );
    let settings = settings_of(&f);
    let skip = excluded(&[&ids[0]]);
    for call in 0..8 {
        let got = resolve_provider_proxy_pool_id(&f.repo, "opencode", &skip, settings.as_ref());
        assert_eq!(got, Ok(ids[1].clone()), "call {call}: an excluded pool must never be selected");
    }
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestResolveProviderProxyPoolID_AllPoolsExcludedFallsThrough
#[test]
fn all_pools_excluded_falls_through() {
    let _guard = serial();
    reset_pool_rotation_cursor("opencode");
    let (f, ids) = rotation_fixture(
        r#"{"providerStrategies":{"opencode":{"rotateStrategy":"round-robin"}}}"#,
        2,
    );
    let settings = settings_of(&f);
    let skip = excluded(&[&ids[0], &ids[1]]);
    assert_eq!(
        resolve_provider_proxy_pool_id(&f.repo, "opencode", &skip, settings.as_ref()),
        Err(NoUsablePool),
        "every pool excluded is errNoUsablePool, not a client-visible failure"
    );
    let mut data = ConnectionData::default();
    apply_provider_proxy_pool(&mut data, &f.repo, settings.as_ref(), "opencode", &skip);
    assert_eq!(data.proxy_pool_id, "", "bound pool must be empty once every pool is excluded");
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestResolveProviderProxyPoolID_KeyedProviderRotatesAfterFreeTierExclusion
#[test]
fn a_keyed_provider_rotates_after_a_free_tier_exclusion() {
    let _guard = serial();
    reset_pool_rotation_cursor("opencode-zen");
    let (f, ids) = rotation_fixture(
        r#"{"providerStrategies":{"opencode-zen":{"rotateStrategy":"round-robin"}}}"#,
        2,
    );
    let settings = settings_of(&f);
    assert_eq!(
        resolve_provider_proxy_pool_id(&f.repo, "opencode-zen", &none(), settings.as_ref()),
        Ok(String::new()),
        "a keyed provider's rotation is account rotation until a refusal"
    );
    assert_eq!(
        resolve_provider_proxy_pool_id(&f.repo, "opencode-zen", &excluded(&[&ids[0]]), settings.as_ref()),
        Ok(ids[1].clone()),
        "a free-tier exclusion must rotate the egress"
    );
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestModelScopedError_FreeTierForbiddenIsNotModelScoped
#[test]
fn a_free_tier_forbidden_is_not_model_scoped() {
    let body = br#"{"error":{"type":"FreeTierError","message":"free tier can only be used from within OpenCode"}}"#;
    assert!(
        !busbar_chat::fallback::is_model_scoped_error(
            403,
            &busbar_chat::retry::extract_error_text(body),
            "jev-1.13-free",
            &[body.as_slice()],
        ),
        "a FreeTierError 403 must not be model-scoped; the failover loop rotates the pool instead"
    );
}

// go: internal/handlers/chat/proxy_rotation_keys_test.go::TestProxyPoolRotation_OnlyAppliesToNoAuthProviders
#[test]
fn pool_rotation_only_applies_to_no_auth_providers() {
    let _guard = serial();
    for (name, provider, want_pool) in [
        ("noauth provider rotates", "opencode", true),
        ("keyed provider ignores it", "deepseek", false),
    ] {
        reset_pool_rotation_cursor(provider);
        let (f, ids) = rotation_fixture(
            r#"{"providerStrategies":{
                "opencode": {"rotateStrategy":"round-robin"},
                "deepseek": {"rotateStrategy":"round-robin"}
            }}"#,
            2,
        );
        let got = resolve_provider_proxy_pool(&f.repo, provider);
        if want_pool {
            assert!(ids.contains(&got), "{name}: got {got:?}, want one of the active pools");
        } else {
            assert_eq!(got, "", "{name}: a keyed provider's rotateStrategy is account rotation");
        }
    }
}

// go: internal/handlers/chat/proxy_rotation_keys_test.go::TestProxyPoolRotation_DoesNotArmConnectionRotation
#[test]
fn pool_rotation_does_not_arm_connection_rotation() {
    let _guard = serial();
    let cases = [
        (
            "pool rotation alone leaves connection rotation off",
            r#"{"providerStrategies":{"opencode":{"rotateStrategy":"round-robin"}}}"#,
            "",
            true,
        ),
        (
            "the two rotations are independent",
            r#"{"providerStrategies":{"opencode":{"rotateStrategy":"round-robin","fallbackStrategy":"round-robin","stickyRoundRobinLimit":3}}}"#,
            "round-robin",
            true,
        ),
        (
            "connection rotation alone leaves pool rotation off",
            r#"{"providerStrategies":{"opencode":{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":3}}}"#,
            "round-robin",
            false,
        ),
    ];
    for (name, settings, want_connection_rotation, want_pool) in cases {
        reset_pool_rotation_cursor("opencode");
        let (f, _) = rotation_fixture(settings, 2);
        let got = resolve_provider_proxy_pool(&f.repo, "opencode");
        let strategy = conn_rotation_strategy(settings_of(&f).as_ref(), "opencode");
        assert_eq!(strategy.rotate_strategy, want_connection_rotation, "{name}: connection rotation");
        assert_eq!(!got.is_empty(), want_pool, "{name}: pool rotation selected {got:?}");
    }
}

// go: internal/handlers/chat/proxy_rotation_keys_test.go::TestIsProxyPoolRotation_RejectsSticky
#[test]
fn pool_rotation_rejects_sticky() {
    for (value, want) in [
        ("round-robin", true),
        ("roundrobin", true),
        ("random", true),
        (" Round-Robin ", true),
        ("sticky", false),
        ("Sticky", false),
        ("none", false),
        ("", false),
        ("fill-first", false),
    ] {
        assert_eq!(is_proxy_pool_rotation(value), want, "{value:?}");
    }
}

// go: internal/handlers/chat/proxy_rotation_keys_test.go::TestPoolRotation_CursorsAreIndependentPerProvider
#[test]
fn pool_rotation_cursors_are_independent_per_provider() {
    let _guard = serial();
    let f = fixture();
    f.raw_settings("{}");
    let ids = insert_pools(&f, 3);
    reset_pool_rotation_cursor("opencode");
    reset_pool_rotation_cursor("blackbox");
    let pick = |provider: &str, n: usize| -> Vec<String> {
        (0..n)
            .map(|_| {
                rotated_active_proxy_pool_within(&f.repo, provider, "round-robin", &none())
                    .expect("pool")
            })
            .collect()
    };
    for provider in ["opencode", "blackbox"] {
        let order = pick(provider, 3);
        let seen: HashSet<&String> = order.iter().collect();
        assert_eq!(seen.len(), 3, "{provider} rotation visited {} of 3 pools ({order:?})", seen.len());
        assert!(order.iter().all(|id| ids.contains(id)));
    }
    // One blackbox request is enough to tell the two apart: a shared counter would shift
    // opencode's next pick by one.
    let before = pick("opencode", 3);
    let _ = pick("blackbox", 1);
    let after = pick("opencode", 3);
    assert_eq!(before, after, "blackbox's traffic moved opencode's cursor");
}

// go: internal/handlers/chat/proxy_rotation_keys_test.go::TestPoolRotation_AliasesShareOneCursor
#[test]
fn pool_rotation_aliases_share_one_cursor() {
    let _guard = serial();
    reset_pool_rotation_cursor("opencode");
    let (f, _) = rotation_fixture(
        r#"{"providerStrategies":{"opencode":{"rotateStrategy":"round-robin"}}}"#,
        3,
    );
    let order: Vec<String> = (0..3).map(|_| resolve_provider_proxy_pool(&f.repo, "oc")).collect();
    let seen: HashSet<&String> = order.iter().collect();
    assert_eq!(seen.len(), 3, "alias rotation visited {} of 3 pools ({order:?})", seen.len());
}

// go: internal/handlers/chat/proxy_rotation_keys_test.go::TestResolveProviderProxyPoolID_KeyedExclusionNeverSelectsExcludedPool
#[test]
fn keyed_exclusion_never_selects_the_excluded_pool() {
    let _guard = serial();
    reset_pool_rotation_cursor("opencode-zen");
    let (f, ids) = rotation_fixture(
        r#"{"providerStrategies":{"opencode-zen":{"rotateStrategy":"round-robin"}}}"#,
        2,
    );
    let settings = settings_of(&f);
    let skip = excluded(&[&ids[1]]);
    for call in 0..6 {
        assert_eq!(
            resolve_provider_proxy_pool_id(&f.repo, "opencode-zen", &skip, settings.as_ref()),
            Ok(ids[0].clone()),
            "call {call}: excluded pool was selected"
        );
    }
}

// go: internal/handlers/chat/proxy_pool_alias_test.go::TestResolveProviderProxyPoolID_ReadsEveryProviderKey
#[test]
fn reads_every_provider_key() {
    for (name, stored_as, asked_for) in [
        ("no-auth provider stored under its alias", "mmf", "mimo-free"),
        ("cline stored under its alias", "cl", "clinepass"),
        ("opencode-go stored under ocg", "ocg", "opencode-go"),
        ("opencode stored under oc", "oc", "opencode"),
        ("opencode-zen stored under ocz", "ocz", "opencode-zen"),
        ("antigravity stored under ag", "ag", "antigravity"),
    ] {
        let f = fixture();
        let updates = json!({"providerStrategies": {stored_as: {"proxyPoolId": "pool-x"}}});
        f.repo
            .update_settings_raw(updates.as_object().expect("updates"))
            .expect("write settings");
        assert_eq!(
            resolve_provider_proxy_pool(&f.repo, asked_for),
            "pool-x",
            "{name}: ResolveProviderProxyPoolID({asked_for:?}) must read the pool stored under {stored_as:?}"
        );
    }
}

// go: internal/handlers/chat/proxy_pool_rotation_concurrency_test.go::TestPoolRotationCursorIsClaimedAtomically
#[test]
fn the_pool_rotation_cursor_is_claimed_atomically() {
    const POOLS: usize = 128;
    let _guard = serial();
    let f = fixture();
    for index in 0..POOLS {
        insert_pool(
            &f,
            &format!("atomic-pool-{index}"),
            &json!({
                "name": format!("Atomic {index}"),
                "urls": [format!("socks5://u:p@10.0.0.{index}:1080")],
                "type": "socks5"
            })
            .to_string(),
            true,
            "2026-11-18T00:00:00Z",
        );
    }
    reset_pool_rotation_cursor("gemini");
    let barrier = std::sync::Barrier::new(POOLS);
    let picked: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..POOLS)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    rotated_active_proxy_pool_within(&f.repo, "gemini", "round-robin", &none())
                })
            })
            .collect();
        workers
            .into_iter()
            .filter_map(|worker| worker.join().expect("worker").ok())
            .collect()
    });
    reset_pool_rotation_cursor("gemini");
    assert_eq!(picked.len(), POOLS, "a walk returned an error");
    let distinct: HashSet<&String> = picked.iter().collect();
    assert_eq!(
        distinct.len(),
        POOLS,
        "{POOLS} concurrent calls returned only {} distinct pools: the cursor is read and written non-atomically",
        distinct.len()
    );
}

// go: internal/handlers/chat/proxy_pool_rotation_concurrency_test.go::TestAdvancePoolCursorPastNeverMovesBackwards
#[test]
fn advancing_the_pool_cursor_never_moves_backwards() {
    let cursor = AtomicU64::new(0);
    for (name, from, target, want) in [
        ("advances from zero", 0, 1, 1),
        ("advances past a scanned run", 1, 4, 4),
        ("ignores an equal target", 4, 4, 4),
        ("refuses to move backwards", 4, 2, 4),
        ("refuses to rewind to zero", 9, 0, 9),
    ] {
        cursor.store(from, Ordering::SeqCst);
        advance_pool_cursor_past(&cursor, target);
        assert_eq!(cursor.load(Ordering::SeqCst), want, "{name}");
    }
}

// go: internal/handlers/chat/noauth_proxy_test.go::TestGetBestConnection_NoAuth_WithProxyStrategy
#[test]
fn a_no_auth_connection_takes_the_strategy_pool() {
    let f = fixture();
    let ids = insert_pools(&f, 1);
    let settings = json!({"providerStrategies": {"mimo-free": {"proxyPoolId": ids[0], "rotateStrategy": "none"}}});
    f.raw_settings(&settings.to_string());
    let selected = f
        .state
        .get_best_connection("mimo-free", "", &[], "", &SelectCtx::default())
        .expect("a virtual connection for a no-auth provider");
    assert_eq!(selected.data.proxy_pool_id, ids[0], "the pool from the settings strategy");
}

// go: internal/handlers/chat/noauth_proxy_test.go::TestResolveProviderProxyPoolID_CrossAlias
#[test]
fn a_provider_pool_is_found_across_aliases() {
    let f = fixture();
    for (stored_as, pool, asked_for) in [
        ("antigravity", "pool-antigravity-123", "antigravity"),
        ("antigravity", "pool-antigravity-123", "ag"),
        ("opencode", "pool-opencode-456", "oc"),
        ("cline", "pool-cline-789", "clinepass"),
    ] {
        f.raw_settings(&json!({"providerStrategies": {stored_as: {"proxyPoolId": pool}}}).to_string());
        assert_eq!(
            resolve_provider_proxy_pool(&f.repo, asked_for),
            pool,
            "{asked_for} must inherit {pool} from the {stored_as} strategy"
        );
    }
}

// go: internal/handlers/chat/noauth_proxy_test.go::TestGetBestConnection_Opencode_InheritsProxyFromStrategy
#[test]
fn an_opencode_virtual_connection_inherits_the_strategy_pool() {
    let f = fixture();
    f.raw_settings(r#"{"providerStrategies":{"opencode":{"proxyPoolId":"pool-vercel-relay-xyz"}}}"#);
    let selected = f
        .state
        .get_best_connection("opencode", "", &[], "", &SelectCtx::default())
        .expect("a virtual connection for opencode");
    assert_eq!(selected.data.proxy_pool_id, "pool-vercel-relay-xyz");
}
