use super::fixtures::{TERRAFORM_APPLY_FAIL_FIXTURE, TERRAFORM_APPLY_OK_FIXTURE};
use super::*;

// go: internal/tokensaver/terraform_apply_filter_test.go::TestTerraformApplyFilterKeepsPlanAndSummary
#[test]
fn keeps_plan_and_summary() {
    let got = tool_result("terraform apply -auto-approve", TERRAFORM_APPLY_OK_FIXTURE);
    for want in [
        "Terraform will perform the following actions:",
        "  # aws_instance.web will be created",
        "  + resource \"aws_instance.web\" {",
        "      + ami           = \"ami-0abc123def4567890\"\n",
        "      + instance_type = \"t3.micro\"\n",
        "Plan: 1 to add, 0 to change, 0 to destroy.\n",
        "Apply complete! Resources: 1 added, 0 changed, 0 destroyed.",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "Terraform used the selected providers",
        "Resource actions are indicated",
        "Still creating...",
        "Enter a value: yes",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(TERRAFORM_APPLY_OK_FIXTURE));
}

// go: internal/tokensaver/terraform_apply_filter_test.go::TestTerraformApplyFilterKeepsErrorPayload
#[test]
fn keeps_error_payload() {
    let got = tool_result(
        "terraform apply -auto-approve",
        TERRAFORM_APPLY_FAIL_FIXTURE,
    );
    for want in [
        "Error: creating EC2 Instance: InvalidAMIID.NotFound: The image id 'ami-9999' does not exist",
        "with aws_instance.web,",
        "on main.tf line 24, in resource \"aws_instance.web\":",
        "   24:     ami = \"ami-9999\"",
        "  # aws_instance.web will be created",
        "Plan: 1 to add, 0 to change, 0 to destroy.\n",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "Terraform used the selected providers",
        "Enter a value: yes",
        "Still creating",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
}

// go: internal/tokensaver/terraform_apply_filter_test.go::TestTerraformPlanFilterStillKeepsPlan
#[test]
fn plan_filter_still_keeps_plan() {
    let mut input = String::from("Refreshing state... [id=i-0def4567890abcdef]\n");
    for i in 0..12 {
        input.push_str(&format!("Refreshing state... [id=i-0feedbee{i}]\n"));
    }
    input.push_str("Terraform will perform the following actions:\n  # aws_instance.web will be updated in-place\n  ~ resource \"aws_instance.web\" {\n        instance_type = \"t3.small\"\n    }\nPlan: 0 to add, 1 to change, 0 to destroy.\n");
    let got = tool_result("terraform plan", &input);
    for want in [
        "Terraform will perform the following actions:",
        "  # aws_instance.web will be updated in-place",
        "Plan: 0 to add, 1 to change, 0 to destroy.",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(!got.contains("Refreshing state"), "{got}");
}

// go: internal/tokensaver/terraform_apply_filter_test.go::TestTerraformApplyFilterNoOpOnOtherSubcommands
#[test]
fn no_op_on_other_subcommands() {
    let mut input = String::from("aws_instance.web = \"i-0def4567890abcdef\"\n");
    for i in 0..12 {
        input.push_str(&format!("key{i} = \"value{i}\"\n"));
    }
    assert_eq!(tool_result("terraform output", &input), input);
}
