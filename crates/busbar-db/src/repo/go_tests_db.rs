use super::fixtures;
use busbar_policy::budget::Spend;

#[test]
// go: internal/db/teams_test.go::TestTeamSpendUsesBudgetReaderInterface
fn test_team_spend_uses_budget_reader_interface() {
    let (_file, repo) = fixtures::repo().expect("schema fixture");
    let spend = repo
        .spend_for_team_since("missing", "2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z")
        .expect("unknown team spend");
    assert_eq!(spend, Spend::default());
}
