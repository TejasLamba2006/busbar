use crate::attempt::{AttemptRequest, ModelAttempt};
use busbar_core::ClientFormat;
use serde_json::Value;
use std::collections::HashMap;

pub fn parse_intent_label(reply: &[u8], vocabulary: &[String]) -> Option<String> {
    if reply.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(reply).to_lowercase();
    vocabulary
        .iter()
        .filter(|label| !label.trim().is_empty())
        .filter_map(|label| text.find(&label.to_lowercase()).map(|index| (index, label)))
        .min_by_key(|(index, _)| *index)
        .map(|(_, label)| label)
        .cloned()
}

pub fn narrow_members_by_intent(
    members: &[String],
    labels_by_member: &HashMap<String, Vec<String>>,
    label: &str,
) -> (Vec<String>, bool) {
    if label.is_empty() || members.len() <= 1 || labels_by_member.is_empty() {
        return (members.to_vec(), false);
    }
    let has_declared_match = members.iter().any(|member| {
        labels_by_member.get(member).is_some_and(|labels| {
            !labels.is_empty()
                && labels
                    .iter()
                    .any(|declared| declared.trim().eq_ignore_ascii_case(label.trim()))
        })
    });
    let narrowed = members
        .iter()
        .filter(|member| {
            labels_by_member.get(*member).is_none_or(|labels| {
                labels.is_empty()
                    || labels
                        .iter()
                        .any(|declared| declared.trim().eq_ignore_ascii_case(label.trim()))
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    if !has_declared_match || narrowed.is_empty() || narrowed.len() == members.len() {
        return (members.to_vec(), false);
    }
    (narrowed, true)
}

/// The operator's comma-separated vocabulary, trimmed with empties dropped.
pub fn intent_vocabulary(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn labels_from_members_json(
    raw: &str,
) -> Result<HashMap<String, Vec<String>>, serde_json::Error> {
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    serde_json::from_str(raw)
}

pub fn intent_body(body: &Value, vocabulary: &[String]) -> Option<Value> {
    let messages = body.get("messages")?.as_array()?.clone();
    Some(serde_json::json!({"messages": messages, "vocabulary": vocabulary}))
}

pub async fn route_by_intent(
    attempt: &dyn ModelAttempt,
    members: &[String],
    body: &Value,
    model: &str,
    vocabulary: &[String],
    labels_by_member: &HashMap<String, Vec<String>>,
    client_format: ClientFormat,
) -> (Vec<String>, Option<String>) {
    if members.len() <= 1
        || model.is_empty()
        || vocabulary.is_empty()
        || labels_by_member.is_empty()
    {
        return (members.to_vec(), None);
    }
    let Some(classifier_body) = intent_body(body, vocabulary) else {
        return (members.to_vec(), None);
    };
    let Ok(response) = attempt
        .attempt(AttemptRequest {
            model: model.to_owned(),
            body: classifier_body,
            stream: false,
            client_format,
        })
        .await
    else {
        return (members.to_vec(), None);
    };
    if !(200..300).contains(&response.status) {
        return (members.to_vec(), None);
    }
    let crate::attempt::ExecBody::Buffered(reply) = response.body else {
        return (members.to_vec(), None);
    };
    let Some(label) = parse_intent_label(&reply, vocabulary) else {
        return (members.to_vec(), None);
    };
    let (narrowed, changed) = narrow_members_by_intent(members, labels_by_member, &label);
    (narrowed, changed.then_some(label))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::attempt::{ExecBody, ModelAttempt};
    use bytes::Bytes;
    use http::HeaderMap;
    use busbar_core::{Error, Result};
    use busbar_executor::{ExecMetrics, ExecResponse};
    use std::sync::Arc;

    struct Classifier;

    #[async_trait::async_trait]
    impl ModelAttempt for Classifier {
        async fn attempt(&self, request: AttemptRequest) -> Result<ExecResponse> {
            assert_eq!(request.model, "classifier/model");
            Ok(ExecResponse {
                status: 200,
                headers: HeaderMap::new(),
                body: ExecBody::Buffered(Bytes::from_static(
                    br#"{"choices":[{"message":{"content":"quick"}}]}"#,
                )),
                metrics: Arc::new(ExecMetrics::default()),
            })
        }
    }

    #[tokio::test]
    async fn classifier_routes_to_matching_members_and_fails_open_on_transport_error() {
        let members = vec!["provider/strong".into(), "provider/cheap".into()];
        let labels = HashMap::from([
            ("provider/strong".into(), vec!["strong".into()]),
            ("provider/cheap".into(), vec!["quick".into()]),
        ]);
        let (routed, label) = route_by_intent(
            &Classifier,
            &members,
            &serde_json::json!({"messages":[{"role":"user","content":"hi"}]}),
            "classifier/model",
            &["strong".into(), "quick".into()],
            &labels,
            busbar_core::ClientFormat::Chat,
        )
        .await;
        assert_eq!(routed, ["provider/cheap"]);
        assert_eq!(label.as_deref(), Some("quick"));
    }

    struct BrokenClassifier;

    #[async_trait::async_trait]
    impl ModelAttempt for BrokenClassifier {
        async fn attempt(&self, _request: AttemptRequest) -> Result<ExecResponse> {
            Err(Error::Transport("classifier unavailable".into()))
        }
    }

    #[tokio::test]
    async fn classifier_failure_preserves_original_order() {
        let members = vec!["provider/strong".into(), "provider/cheap".into()];
        let (routed, label) = route_by_intent(
            &BrokenClassifier,
            &members,
            &serde_json::json!({"messages":[]}),
            "classifier/model",
            &["quick".into()],
            &HashMap::from([("provider/cheap".into(), vec!["quick".into()])]),
            busbar_core::ClientFormat::Chat,
        )
        .await;
        assert_eq!(routed, members);
        assert_eq!(label, None);
    }

    #[test]
    fn intent_narrowing_fails_open_for_unserved_label() {
        let members = [
            "strong/model".into(),
            "cheap/model".into(),
            "general/model".into(),
        ];
        let labels = HashMap::from([
            ("strong/model".into(), vec!["strong".into()]),
            ("cheap/model".into(), vec!["cheap".into()]),
        ]);
        assert_eq!(
            narrow_members_by_intent(&members, &labels, "strong"),
            (vec!["strong/model".into(), "general/model".into()], true)
        );
        assert_eq!(
            narrow_members_by_intent(&members, &labels, "unknown"),
            (members.to_vec(), false)
        );
        assert_eq!(
            parse_intent_label(b"Looks like QUICK work", &["strong".into(), "quick".into()]),
            Some("quick".into())
        );
    }
}
