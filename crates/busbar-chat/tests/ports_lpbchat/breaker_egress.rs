use std::time::Duration;

use busbar_chat::resilience_admit::{GateConfig, resilience_admit, resilience_report};
use busbar_resilience::resilience::{Controller, Options, SemaphoreOptions, State};

fn controller(threshold: u32, reset: Duration) -> Controller {
    Controller::new(
        Options { failure_threshold: threshold, reset_timeout: reset, ..Options::default() },
        SemaphoreOptions { max_concurrency: 4, timeout: Duration::from_secs(2), ..SemaphoreOptions::default() },
    )
}

fn config(pool: &str) -> GateConfig {
    GateConfig {
        base_url: "https://upstream.example/v1/chat/completions".into(),
        proxy_pool_id: pool.into(),
        ..GateConfig::default()
    }
}

// go: internal/handlers/chat/breaker_egress_test.go::TestBreakerScopedPerEgress
#[tokio::test]
async fn breaker_is_scoped_per_egress() {
    let provider = "port-breaker-scoped-per-egress";
    let controller = controller(3, Duration::from_secs(60));
    for _ in 0..3 {
        resilience_report(Some(&controller), provider, &config("pool-a"), 502);
    }
    assert!(resilience_admit(Some(&controller), provider, &config("pool-a")).await.is_none());
    assert!(resilience_admit(Some(&controller), provider, &config("")).await.is_some());
    assert!(resilience_admit(Some(&controller), provider, &config("pool-b")).await.is_some());
}

// go: internal/handlers/chat/breaker_egress_test.go::TestDirectPathBreakerUsesBareProviderName
#[tokio::test]
async fn direct_breaker_uses_provider_name() {
    let provider = "port-direct-breaker-name";
    let controller = controller(2, Duration::from_secs(60));
    for _ in 0..2 {
        resilience_report(Some(&controller), provider, &config(""), 502);
    }
    assert!(resilience_admit(Some(&controller), provider, &config("")).await.is_none());
    let status = controller.registry.all_breaker_statuses().into_iter()
        .find(|status| status.name == provider).expect("direct status uses bare name");
    assert_eq!(status.state, State::Open);
}

// go: internal/handlers/chat/breaker_egress_test.go::TestEgressRecoveryIsIndependent
#[tokio::test]
async fn one_egress_recovery_does_not_close_another_breaker() {
    let provider = "port-egress-recovery-independent";
    // Long enough that a stalled test machine still sees both breakers open.
    let controller = controller(2, Duration::from_secs(2));
    let direct = config("");
    let pool = config("pool-a");
    for _ in 0..2 {
        resilience_report(Some(&controller), provider, &direct, 502);
        resilience_report(Some(&controller), provider, &pool, 502);
    }
    assert!(resilience_admit(Some(&controller), provider, &direct).await.is_none(), "direct breaker should be open");
    assert!(resilience_admit(Some(&controller), provider, &pool).await.is_none(), "pool breaker should be open");
    tokio::time::sleep(Duration::from_millis(2100)).await;
    for cfg in [&direct, &pool] {
        assert!(resilience_admit(Some(&controller), provider, cfg).await.is_some());
        resilience_report(Some(&controller), provider, cfg, 200);
    }
    let statuses = controller.registry.all_breaker_statuses();
    let direct_status = statuses.iter().find(|status| status.name == provider).expect("direct breaker");
    let pool_status = statuses.iter().find(|status| status.name == format!("{provider}|pool-a")).expect("pool breaker");
    assert_eq!(direct_status.state, State::Closed);
    assert_eq!(pool_status.state, State::Closed);
}
