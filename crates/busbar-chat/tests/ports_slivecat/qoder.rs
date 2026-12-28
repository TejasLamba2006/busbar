//! Go `live_catalog_qoder_team_test.go`: a Teams connection's live catalogue comes from the CN
//! gateway's signed model list, never the intl host.

use busbar_chat::live_catalog::{Endpoints, resolve};

use crate::{Answer, conn, fixture_with, upstream};

const CN_MODEL_LIST: &str = "https://gateway.qoder.com.cn/algo/api/v2/model/list";

// go: internal/handlers/chat/live_catalog_qoder_team_test.go::TestQoderTeamLiveCatalogUsesCNModelList
#[tokio::test]
async fn qoder_team_catalog_is_the_cn_model_list() {
    // A cross-wired host would sign the request for one deployment and send it to the other.
    assert_eq!(busbar_executor::qoder_model_list_url("qoder-team", "dt-team"), CN_MODEL_LIST);

    let up = upstream(|_, _| {
        Answer::json(r#"{"chat":[{"key":"qfmodel","display_name":"Qwen Flash","enable":true}]}"#)
    })
    .await;
    let fixture = fixture_with(Endpoints {
        qoder: Some(up.url.clone()),
        ..Endpoints::default()
    });
    let row = conn(
        "c1",
        "qoder-team",
        r#"{"accessToken":"dt-team","providerSpecificData":{"userId":"u-1","machineId":"m-1"}}"#,
    );
    let got = resolve(&fixture.state, &row, "qoder-team")
        .await
        .expect("the live qfmodel entry");
    assert_eq!(got[0].id, "qfmodel", "the live qfmodel entry first");
    assert_eq!(got[0].name, "Qwen Flash");
    assert_eq!(up.last().path, "/algo/api/v2/model/list");
    // The two stable aliases stay routable even when the account's list omits them.
    let ids = got.iter().map(|model| model.id.as_str()).collect::<Vec<_>>();
    assert!(ids.contains(&"smodel") && ids.contains(&"cmodel"), "{ids:?}");
}

// go: internal/handlers/chat/live_catalog_qoder_team_test.go::TestQoderTeamAliasResolvesToCNRegion
#[tokio::test]
async fn qoder_team_alias_resolves_to_the_cn_region() {
    assert_eq!(busbar_executor::qoder_model_list_url("qdteam", "dt-team"), CN_MODEL_LIST);

    let up = upstream(|_, _| Answer::json(r#"{"chat":[{"key":"auto","enable":true}]}"#)).await;
    let fixture = fixture_with(Endpoints {
        qoder: Some(up.url.clone()),
        ..Endpoints::default()
    });
    let row = conn(
        "c1",
        "qdteam",
        r#"{"accessToken":"dt-team","providerSpecificData":{"userId":"u-1","machineId":"m-1"}}"#,
    );
    let got = resolve(&fixture.state, &row, "qoder-team").await.expect("the alias connection's list");
    assert_eq!(got[0].id, "auto");
    assert_eq!(up.hits(), 1);
}
