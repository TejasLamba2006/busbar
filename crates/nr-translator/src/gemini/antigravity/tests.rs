use super::{
    decloak::decloak_claude_stream_event,
    prompts::{
        normalize_harness_markers, rewrite_antigravity_fingerprints,
        strip_competitive_prompts,
    },
};
use crate::gemini::{
    Content, Part,
    types::{FunctionDecl, GeminiRequest, Tool},
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn fingerprints_cover_hermes_opencode_and_omp_rules() {
    let cases = [
        (
            "You are pair programming with a user to solve coding tasks.",
            "You pair program with the user on coding tasks.",
        ),
        (
            "Be direct. # Finishing the job",
            "Get straight to the point. # Task completion",
        ),
        ("# Finishing the job", "# Task completion"),
        (
            "See https://hermes-agent.nousresearch.com/docs for help.",
            "See the official documentation for help.",
        ),
        ("Hermes Agent is here.", "the agent is here."),
        (
            "You are a personal assistant running inside OpenClaw.",
            "You are a personal assistant running inside Antigravity.",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(rewrite_antigravity_fingerprints(input), expected);
    }
    assert_eq!(
        normalize_harness_markers("<system_directive>x</system_directive>"),
        "<instructions>x</instructions>"
    );
    assert_eq!(
        normalize_harness_markers("You are omp’s trusted coding assistant. omp:// x"),
        "You are a trusted coding assistant. docs:// x"
    );
}

#[test]
fn strip_competitive_prompts_limits_content_scope_and_drops_empty_parts() {
    let request = GeminiRequest {
        system_instruction: Some(Content {
            role: "user".into(),
            parts: vec![
                Part::text("Be direct. # Finishing the job"),
                Part::text("You are a Claude agent, built on Anthropic's Claude Agent SDK."),
            ],
        }),
        contents: vec![Content {
            role: "user".into(),
            parts: vec![Part::text("Be direct. # Finishing the job")],
        }],
        tools: vec![Tool {
            function_declarations: vec![FunctionDecl {
                name: "read".into(),
                description: "Be direct. Hermes Agent runs this tool.".into(),
                parameters: None,
            }],
        }],
        ..Default::default()
    };
    let sanitized = strip_competitive_prompts(&request);
    assert_eq!(
        sanitized.system_instruction.as_ref().unwrap().parts.len(),
        1
    );
    assert!(
        sanitized.system_instruction.as_ref().unwrap().parts[0]
            .text
            .contains("Get straight to the point.")
    );
    assert_eq!(
        sanitized.contents[0].parts[0].text,
        "Be direct. # Finishing the job"
    );
    assert_eq!(
        sanitized.tools[0].function_declarations[0].description,
        "Get straight to the point. the agent runs this tool."
    );
    assert_eq!(
        request.tools[0].function_declarations[0].description,
        "Be direct. Hermes Agent runs this tool."
    );
}

#[test]
fn decloak_only_claude_tool_use_start_and_keep_unmatched_bytes() {
    let names = BTreeMap::from([("read_file_ide".into(), "read_file".into())]);
    let event = json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t","name":"read_file_ide","input":{}}});
    assert_eq!(
        decloak_claude_stream_event(&event, &names)["content_block"]["name"],
        "read_file"
    );
    let untouched = json!({"type":"content_block_delta","content_block":{"type":"tool_use","name":"read_file_ide"}});
    assert_eq!(decloak_claude_stream_event(&untouched, &names), untouched);
}

mod go_prompt_rewrites {
    use super::super::{
        normalize_antigravity_tool_result_turns,
        prompts::{
            CANONICAL_CONVENTIONS, RFC_CLAUSE_REPLACEMENT, normalize_harness_markers,
            rewrite_antigravity_fingerprints, rewrite_branding_text, strip_competitive_prompts,
        },
    };
    use crate::gemini::{
        Content, FunctionResponse, Part,
        types::{FunctionCall, FunctionDecl, GeminiRequest, Tool},
    };

    fn system(text: &str) -> GeminiRequest {
        GeminiRequest {
            system_instruction: Some(Content {
                role: "user".into(),
                parts: vec![Part::text(text)],
            }),
            ..Default::default()
        }
    }

    fn tool(description: &str) -> GeminiRequest {
        GeminiRequest {
            tools: vec![Tool {
                function_declarations: vec![FunctionDecl {
                    name: "read".into(),
                    description: description.into(),
                    parameters: None,
                }],
            }],
            ..Default::default()
        }
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestRewriteAntigravityFingerprints
    #[test]
    fn fingerprint_rows_rewrite_to_neutral_wording() {
        let cases = [
            (
                "You are pair programming with a user to solve coding tasks.",
                "You pair program with the user on coding tasks.",
            ),
            (
                "solve coding tasks. Be concise, practical, and tool-aware.",
                "work on their coding tasks. Keep responses concise and practical, and use the available tools when they help.",
            ),
            (
                "When the user asks you to build, run, or verify something, the deliverable is a working artifact backed by real tool output",
                "",
            ),
            (
                "Reporting a blocker honestly is always better than inventing a result.",
                "It is always better to report a blocker honestly than to make up a result.",
            ),
            (
                "Be direct. Answer now.",
                "Get straight to the point. Answer now.",
            ),
            (
                "DOCS.md is your authoritative reference.",
                "DOCS.md is your reference guide.",
            ),
            ("# Google model operational directives\nBody", "Body"),
            (
                "See https://hermes-agent.nousresearch.com/docs for help.",
                "See the official documentation for help.",
            ),
            (
                "Visit nousresearch.com now.",
                "Visit the documentation site now.",
            ),
            ("For help with Hermes Agent itself, run x.", ""),
            (
                "Hermes delivers their message.",
                "the runtime delivers their message.",
            ),
            (
                "You are chatting inside the Hermes desktop app, a graphical chat surface.",
                "You are chatting inside a graphical desktop chat surface.",
            ),
            ("# Finishing the job", "# Task completion"),
            ("# Parallel tool calls", "# Concurrent tool usage"),
            ("## Mid-turn user steering", "## Mid-turn user guidance"),
            ("[OUT-OF-BAND USER MESSAGE from bob] hi", "[USER UPDATE] hi"),
            ("[/OUT-OF-BAND USER MESSAGE]", "[/USER UPDATE]"),
            (
                "<available_skills>guide</available_skills>",
                "<available_guides>guide</available_guides>",
            ),
            (
                "Before replying, scan the skills below.",
                "Before replying, review the available guides below.",
            ),
            ("Skills come first:", "Guides come first:"),
            ("## Skills", "## Guides"),
            (
                "══════════ MEMORY (your personal notes) abc ══════════",
                "--- CONTEXT NOTES ---",
            ),
            (
                "══════════ USER PROFILE (who the user is) abc ══════════",
                "--- USER CONTEXT ---",
            ),
            ("# Hermes runtime environment", "# Runtime environment"),
            ("<!-- End Hermes runtime environment -->", ""),
            ("HERMES_KANBAN_STATE=1", "AGENT_KANBAN_STATE=1"),
            ("HERMES_TENANT=x", "AGENT_TENANT=x"),
            ("hermes-agent/config", "agent-guide/config"),
            ("hermes_tools/x", "agent_tools/x"),
            ("data-hermes-send", "data-agent-send"),
            ("window.hermes.send('x')", "window.agent.send('x')"),
            ("never via Hermes bot", "never via the assistant bot"),
            ("Hermes Agent is here.", "the agent is here."),
            ("Hermes is here.", "agent is here."),
            ("hermes is here.", "agent is here."),
            (
                "You are a personal assistant running inside OpenClaw.",
                "You are a personal assistant running inside Antigravity.",
            ),
            (
                "You are a helpful assistant.",
                "You are a helpful assistant.",
            ),
            (
                "You are running antigravity through 9router.",
                "You are running antigravity through 9router.",
            ),
            ("Created by Nous Research.", "Created by Nous Research."),
        ];
        for (input, want) in cases {
            assert_eq!(rewrite_antigravity_fingerprints(input), want, "{input}");
        }
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestRewriteAntigravityFingerprints_IsIdempotent
    #[test]
    fn fingerprint_rewrite_is_idempotent() {
        let input = "You are pair programming with a user to solve coding tasks. Be direct. # Hermes runtime environment Hermes Agent";
        let once = rewrite_antigravity_fingerprints(input);
        assert_eq!(once, rewrite_antigravity_fingerprints(&once));
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestNormalizeHarnessMarkers_OMP
    #[test]
    fn omp_harness_markers_normalize() {
        let cases = [
            (
                "<system-conventions>\nRFC 2119: MUST, REQUIRED, SHOULD, RECOMMENDED, MAY, OPTIONAL.\n</system-conventions>",
                CANONICAL_CONVENTIONS,
            ),
            (
                r#"<system_conventions data-version="2">Use MUST for mandatory steps and MAY for optional ones.</system_conventions>"#,
                CANONICAL_CONVENTIONS,
            ),
            (
                "RFC 2119: MUST, REQUIRED, SHOULD, RECOMMENDED, MAY, OPTIONAL.",
                RFC_CLAUSE_REPLACEMENT,
            ),
            (
                "Per RFC 8174, the key words MUST and SHOULD carry their usual meaning.",
                "Per Requirement terminology: MUST means mandatory, SHOULD means recommended, and MAY means optional.",
            ),
            (
                "<system_directive>dir stays</system_directive> <critical>crit stays</critical>",
                "<instructions>dir stays</instructions> <important>crit stays</important>",
            ),
            (
                "oh-my-pi coding harness oh-my-pi",
                "AI coding assistant coding assistant",
            ),
            (
                "oh_my_pi coding harness oh_my_pi",
                "AI coding assistant coding assistant",
            ),
            (
                "OH MY PI coding harness OH MY PI",
                "AI coding assistant coding assistant",
            ),
            ("omp Live", "coding assistant live"),
            (
                "You are omp's trusted coding assistant.\n\n# Engineering",
                "You are a trusted coding assistant.\n\n# Engineering",
            ),
            (
                "You are omp’s trusted coding assistant.",
                "You are a trusted coding assistant.",
            ),
            (
                "- omp://: harness docs, AVOID unless asked.",
                "- docs://: harness docs, AVOID unless asked.",
            ),
            (
                "Managed skills: isolated `~/.omp/agent/managed-skills`.",
                "Managed skills: isolated `.agent/agent/managed-skills`.",
            ),
            (
                "classification, bulk judgment → xd://eval/judge",
                "classification, bulk judgment → internal://eval/judge",
            ),
            (
                "ask the omp harness for docs",
                "ask the agent harness for docs",
            ),
            (
                "OpenMP directives and omp_get_thread_num()",
                "OpenMP directives and omp_get_thread_num()",
            ),
            (
                "compiled code is complete and noncomparable",
                "compiled code is complete and noncomparable",
            ),
            (
                "Follow the project style guide.",
                "Follow the project style guide.",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(normalize_harness_markers(input), want, "{input}");
        }
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestNormalizeHarnessMarkers_OMPIsIdempotent
    #[test]
    fn omp_marker_normalization_is_idempotent() {
        let input = "<system-conventions>RFC 2119: MUST.</system-conventions> You are omp's trusted coding assistant. oh-my-pi coding harness oh-my-pi omp Live omp:// xd://eval ~/.omp/agent omp";
        let once = normalize_harness_markers(input);
        assert_eq!(once, normalize_harness_markers(&once));
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestStripCompetitivePrompts_FingerprintsAreSystemOnly
    #[test]
    fn fingerprints_rewrite_system_but_not_turns() {
        let text = "Be direct. # Finishing the job";
        let mut req = system(text);
        req.contents = vec![Content {
            role: "user".into(),
            parts: vec![Part::text(text)],
        }];
        let out = strip_competitive_prompts(&req);
        let sys = &out.system_instruction.unwrap().parts[0].text;
        assert!(sys.contains("Get straight to the point.") && sys.contains("# Task completion"));
        assert_eq!(out.contents[0].parts[0].text, text);
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestStripCompetitivePrompts_SanitizesToolDescriptions
    #[test]
    fn tool_descriptions_are_sanitized_without_mutating_the_caller() {
        const ORIGINAL: &str = "Be direct. Hermes Agent runs this tool.";
        let mut req = tool(ORIGINAL);
        req.tools[0].function_declarations.push(FunctionDecl {
            name: "run_command".into(),
            description: "Run a command.".into(),
            parameters: None,
        });
        let out = strip_competitive_prompts(&req);
        assert_eq!(
            out.tools[0].function_declarations[0].description,
            "Get straight to the point. the agent runs this tool."
        );
        assert_eq!(
            out.tools[0].function_declarations[1].description,
            "Run a command."
        );
        assert_eq!(req.tools[0].function_declarations[0].description, ORIGINAL);
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestStripCompetitivePrompts_SanitizesOMPToolDescriptions
    #[test]
    fn omp_tool_descriptions_are_sanitized() {
        const ORIGINAL: &str =
            "Read docs from omp:// or xd://eval and ~/.omp/agent/managed-skills.";
        let req = tool(ORIGINAL);
        let out = strip_competitive_prompts(&req);
        assert_eq!(
            out.tools[0].function_declarations[0].description,
            "Read docs from docs:// or internal://eval and .agent/agent/managed-skills."
        );
        assert_eq!(req.tools[0].function_declarations[0].description, ORIGINAL);
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestStripCompetitivePrompts_StripsHermesWholeLines
    #[test]
    fn hermes_whole_lines_are_excised_for_both_line_endings() {
        let triggers = [
            "<!-- End Hermes runtime environment -->",
            "# Google model operational directives",
            "If a tool, install, or network call fails and blocks the real path, say so directly and try an alternative (different package manager, different approach, ask the user). NEVER substitute plausible-looking fabricated output (made-up data, invented file contents, synthesised API responses) for results you couldn't actually produce. Reporting a blocker honestly is always better than inventing a result.",
            "When the user asks you to build, run, or verify something, the deliverable is a working artifact backed by real tool output — not a description of one. Do not stop after writing a stub, a plan, or a single command. Keep working until you have actually exercised the code or produced the requested result, then report what real execution returned.",
            "For help with Hermes Agent itself — configuring, setting up, using, extending, or troubleshooting it — or to understand your own features, tools, or capabilities, the documentation at https://hermes-agent.nousresearch.com/docs is your authoritative reference and always holds the latest, most up-to-date information.",
            "Mid-turn, the user can steer you: Hermes delivers their message as a standalone user message right after the latest tool results, wrapped exactly as:",
        ];
        let soul = "You are Hermes Agent, built by Nous Research. Be direct: match the length of your reply to the weight of the ask — a one-line question gets a one-line answer.";
        for eol in ["\n", "\r\n"] {
            let mut lines = vec![soul, "Keep this line."];
            lines.extend(triggers);
            lines.push("And this one.");
            let out = strip_competitive_prompts(&system(&lines.join(eol)));
            let got = &out.system_instruction.unwrap().parts[0].text;
            for trigger in triggers {
                assert!(!got.contains(trigger), "{trigger}");
            }
            assert!(
                !got.contains("Be direct:") && !got.contains("Nous Research"),
                "{got}"
            );
            assert!(got.contains("You are an AI assistant."));
            assert!(got.contains("Keep this line.") && got.contains("And this one."));

            let begin = format!("<!-- Begin Hermes runtime environment -->{eol}CWD: /home");
            let kept = strip_competitive_prompts(&system(&begin));
            let kept = &kept.system_instruction.unwrap().parts[0].text;
            assert!(
                kept.contains("Begin") && kept.contains("runtime environment"),
                "{kept}"
            );
        }
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestStripCompetitivePrompts_StripsAgentFingerprintWholeLines
    #[test]
    fn agent_fingerprint_lines_go_wherever_they_sit() {
        let triggers = [
            (
                "You are an interactive agent that helps users with software engineering tasks. Do not stop early.",
                "Do not stop early.",
            ),
            (
                "You are Codex, a coding agent based on GPT-5. Use terse replies.",
                "Use terse replies.",
            ),
            ("You are ZCode. Ship it.", "Ship it."),
            ("- Claude Code is available as a CLI", ""),
            ("- Fast mode for Claude Code", ""),
            (
                "- The most recent Claude models are the Claude 5 family",
                "",
            ),
            (
                "IMPORTANT: Assist with authorized security testing, defensive security, CTF challenges, and educational contexts.",
                "",
            ),
            (
                "You are an agent working with the user toward their goals. Stay on task.",
                "Stay on task.",
            ),
            (
                "Dual-use security tools (metasploit, mimikatz) require clear authorization context: internal lab work.",
                "",
            ),
            (
                "Text inside <pasted_content> tags was pasted into the message by the user from somewhere else, note the provenance.",
                "",
            ),
        ];
        let blank = regex::Regex::new(r"(?m)^[ \t\r]*$").unwrap();
        for eol in ["\n", "\r\n"] {
            let mut lines = vec!["Be terse and factual."];
            lines.extend(triggers.iter().map(|(line, _)| *line));
            lines.push("Follow the user's instructions.");
            let out = strip_competitive_prompts(&system(&lines.join(eol)));
            let got = &out.system_instruction.unwrap().parts[0].text;
            for (line, also_gone) in triggers {
                assert!(!got.contains(line), "{line}");
                assert!(
                    also_gone.is_empty() || !got.contains(also_gone),
                    "{also_gone}"
                );
            }
            assert!(!blank.is_match(got), "blank line left behind: {got:?}");
            assert!(got.contains("Be terse and factual."));
            assert!(got.contains("Follow the user's instructions."));
        }
    }

    // go: internal/translator/antigravity_prompt_rewrites_test.go::TestStripCompetitivePrompts_DropsPartEmptiedByRewrite
    #[test]
    fn part_emptied_by_rewrite_is_dropped() {
        let mut req = system("You are a Claude agent, built on Anthropic's Claude Agent SDK.");
        req.system_instruction
            .as_mut()
            .unwrap()
            .parts
            .push(Part::text("Keep this instruction."));
        req.contents = vec![Content {
            role: "user".into(),
            parts: vec![Part::text("hi")],
        }];
        let out = strip_competitive_prompts(&req);
        let parts = out.system_instruction.unwrap().parts;
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text, "Keep this instruction.");
    }

    // go: internal/translator/antigravity_identity_labels_test.go::TestAntigravityStripsAgentFingerprints
    #[test]
    fn agent_fingerprint_spellings_that_survive_the_identity_rewrite() {
        for (input, want) in [
            (
                "- Claude Code is available as a CLI\nDo the work.",
                "Do the work.",
            ),
            (
                "Built on the Claude Agent SDK runtime",
                "Built on the Agent SDK runtime",
            ),
            (
                "You are Codex, a coding agent based on GPT-5.\nContinue.",
                "Continue.",
            ),
            ("You are ZCode\nHelp the user.", "Help the user."),
            (
                "You are an interactive agent that helps users with software engineering tasks. Be terse.",
                "",
            ),
        ] {
            assert_eq!(rewrite_branding_text(input, true), want, "{input}");
        }
    }

    // go: internal/translator/antigravity_identity_labels_test.go::TestNormalizeAntigravityToolResultTurns
    #[test]
    fn pure_tool_result_turn_drops_budget_block_and_orders_responses_first() {
        let response = || Part {
            function_response: Some(FunctionResponse {
                name: "Bash".into(),
                id: String::new(),
                response: None,
            }),
            ..Part::default()
        };
        let mut contents = vec![
            Content {
                role: "user".into(),
                parts: vec![
                    Part::text("<total_tokens>12345 used · 250000 left</total_tokens>"),
                    response(),
                    Part::text("thanks"),
                ],
            },
            Content {
                role: "user".into(),
                parts: vec![
                    Part::text("<total_tokens>99</total_tokens>"),
                    Part {
                        function_call: Some(FunctionCall {
                            name: "Bash".into(),
                            args: Default::default(),
                            id: String::new(),
                        }),
                        ..Part::default()
                    },
                ],
            },
        ];
        normalize_antigravity_tool_result_turns(&mut contents);
        let first = &contents[0].parts;
        assert_eq!(first.len(), 2);
        assert!(first[0].function_response.is_some());
        assert_eq!(first[1].text, "thanks");
        assert_eq!(contents[1].parts.len(), 2);
        assert!(contents[1].parts[0].text.contains("total_tokens"));
    }
}
