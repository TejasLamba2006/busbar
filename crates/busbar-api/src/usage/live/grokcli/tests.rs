use super::*;
use crate::usage::live::testutil::{Reply, client, serve};

// go: internal/handlers/dashboard/usage_providers_test.go::TestGrokMakeQuota
#[test]
fn grok_make_quota_rows() {
    let q = grok_make_quota(30.0, 100.0, "");
    assert_eq!(q["used"].as_f64(), Some(30.0));
    assert_eq!(q["total"].as_f64(), Some(100.0));
    assert_eq!(q["remainingPercentage"].as_f64(), Some(70.0));
    let q = grok_make_quota(5.0, 0.0, "");
    assert_eq!(q["total"], 0);
    assert_eq!(
        q["unlimited"], true,
        "zero total must be an unlimited row: {q:?}"
    );
}

// go: internal/handlers/dashboard/usage_tier_regex_bench_test.go::TestSubAccessTierClassification
#[test]
fn sub_access_tier_classification() {
    for (tier, want) in [
        ("pro", true),
        ("enterprise", true),
        ("team", true),
        ("free", false),
        ("none", false),
        ("null", false),
        ("", false),
        ("FREE", false),
    ] {
        let mut billing = Obj::new();
        let mut user = Obj::new();
        if !tier.is_empty() {
            billing.insert("tier".into(), json!(tier));
            user.insert("tier".into(), json!(tier));
        }
        assert_eq!(sub_access_of(&billing, &user), want, "tier {tier:?}");
    }
}

/// Counts the allocations the current thread makes while a measurement is open; other threads
/// (the parallel test harness) never move it.
mod alloc_count {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    pub struct Counting;

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            COUNT.with(|count| {
                if let Some(seen) = count.get() {
                    count.set(Some(seen + 1));
                }
            });
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { System.dealloc(pointer, layout) }
        }
    }

    pub fn allocations_in(run: impl FnOnce()) -> usize {
        COUNT.with(|count| count.set(Some(0)));
        run();
        COUNT.with(|count| count.replace(None)).unwrap_or(0)
    }
}

#[global_allocator]
static ALLOCATOR: alloc_count::Counting = alloc_count::Counting;

// go: internal/handlers/dashboard/usage_tier_regex_bench_test.go::TestSubAccessTierCheckAllocationBound
#[test]
fn sub_access_tier_check_allocation_bound() {
    let mut billing = Obj::new();
    let mut user = Obj::new();
    billing.insert("tier".into(), json!("pro"));
    user.insert("tier".into(), json!("pro"));
    // Warm every lazy path once so the measurement sees the steady state.
    std::hint::black_box(sub_access_of(&billing, &user));

    const RUNS: usize = 100;
    let total = alloc_count::allocations_in(|| {
        for _ in 0..RUNS {
            std::hint::black_box(sub_access_of(&billing, &user));
        }
    });
    let average = total as f64 / RUNS as f64;
    assert!(
        average <= 2.0,
        "sub_access_of allocates {average:.1} objects per call (bound 2): the tier regex is being recompiled"
    );
}

#[tokio::test]
async fn fetch_maps_billing_to_quota_rows() {
    let mock = serve(|seen| {
        if seen.path == "/billing" {
            Reply::json(r#"{"config":{"monthlyLimit":200,"includedUsed":50,"billingPeriodEnd":"2026-02-01T00:00:00Z"}}"#)
        } else {
            Reply::json(r#"{"subscription":{"tier":"super_grok"}}"#)
        }
    })
    .await;
    let urls = Urls {
        billing: format!("{}/billing", mock.url),
        user: format!("{}/user", mock.url),
    };
    let res = fetch_grok_cli_usage(&client(), &urls, "tok", &Obj::new()).await;
    assert_eq!(res.plan, "Super Grok");
    let monthly = &res.quotas["Monthly included"];
    assert_eq!(monthly["remainingPercentage"].as_f64(), Some(75.0));
    assert_eq!(monthly["resetAt"], "2026-02-01T00:00:00Z");
    assert_eq!(mock.calls()[0].header("authorization"), "Bearer tok");
}
