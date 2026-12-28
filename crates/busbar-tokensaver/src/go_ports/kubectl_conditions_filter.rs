use super::fixtures::KUBECTL_DESCRIBE_FIXTURE;
use super::*;

// go: internal/tokensaver/kubectl_conditions_filter_test.go::TestKubectlFilterKeepsFailingConditions
#[test]
fn keeps_failing_conditions() {
    let got = tool_result("kubectl describe pod api-7d8", KUBECTL_DESCRIBE_FIXTURE);
    for want in [
        "  Ready             False ",
        "  ContainersReady   False ",
        "      Exit Code:    137",
        "    Restart Count:  5",
        "      Reason:       CrashLoopBackOff",
        "  Warning  BackOff    11m   kubelet            Back-off restarting failed container api in pod api-7d8_default(abc)",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "managedFields",
        "creationTimestamp",
        "resourceVersion",
        "Start Time:",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(KUBECTL_DESCRIBE_FIXTURE));
}

// go: internal/tokensaver/kubectl_conditions_filter_test.go::TestKubectlFilterWideListingKeepsFailingRow
#[test]
fn wide_listing_keeps_failing_row() {
    let mut input = String::from("NAME       READY   STATUS             RESTARTS   AGE   NODE\n");
    for i in 0..10 {
        input.push_str(&format!(
            "svc-{i}      1/1     Running            0          2h    node-{}\n",
            i % 3 + 1
        ));
    }
    input.push_str("web-2c4    0/1     CrashLoopBackOff   5          12m   node-3\ndb-9f1     1/1     Running            0          2h    node-4\n");
    let got = tool_result("kubectl get pods -o wide", &input);
    for want in [
        "NAME       READY   STATUS             RESTARTS   AGE   NODE",
        "web-2c4    0/1     CrashLoopBackOff   5          12m   node-3",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(!got.contains("api-7d8"), "{got}");
}

// go: internal/tokensaver/kubectl_conditions_filter_test.go::TestKubectlFilterSkipsJSONOutput
#[test]
fn skips_json_output() {
    let input = "{\n  \"apiVersion\": \"v1\",\n  \"kind\": \"Pod\",\n  \"items\": [\n    { \"metadata\": { \"name\": \"api-7d8\" } }\n  ]\n}\n";
    assert_eq!(tool_result("kubectl get pods -o json", input), input);
}
