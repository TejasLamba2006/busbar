use super::free_pi_ads::{
    Ad, Creative, MAX_WARM_ADS, PENDING, WARM_TTL, store_pending_ad, store_warm_for_test,
    warm_count,
};

fn ad(id: &str) -> Ad {
    Ad {
        ad_id: id.into(),
        click_token: "click".into(),
        imp_url: String::new(),
        click_url: None,
        creative: Creative {
            title: id.into(),
            body: String::new(),
            cta: String::new(),
            image_url: String::new(),
        },
        source: None,
    }
}

// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiWarmAdExpires
#[test]
fn warm_ad_expires_from_fetch_time() {
    let stale = format!("stale-{}", uuid::Uuid::new_v4());
    store_warm_for_test(
        stale.clone(),
        ad("old"),
        WARM_TTL + std::time::Duration::from_secs(1),
    );
    assert_eq!(warm_count(), 0);
    let pending = super::free_pi_ads::test_take_warm(&stale);
    assert!(pending.is_none());
}

// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiWarmCacheIsBounded
#[test]
fn warm_ad_cache_is_bounded() {
    for i in 0..(MAX_WARM_ADS + 8) {
        store_warm_for_test(
            format!("warm-{}-{i}", std::process::id()),
            ad("ad"),
            std::time::Duration::ZERO,
        );
    }
    assert!(warm_count() <= MAX_WARM_ADS);
}

// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiPendingAdsAreBounded
#[test]
fn pending_ad_replacing_same_connection_keeps_single_record() {
    let connection_id = format!("replace-{}", uuid::Uuid::new_v4());
    store_pending_ad(connection_id.clone(), ad("first"));
    store_pending_ad(connection_id.clone(), ad("second"));
    assert_eq!(PENDING.lock().unwrap()[&connection_id].ad.ad_id, "second");
}
