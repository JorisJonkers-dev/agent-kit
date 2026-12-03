//! Tests for the advisor's input, the packet it is shown, its prompt and the signature of a failure.

use crate::advisor::{context, dedupe, diff_stat, hunks_named, prompt, read_advisor, signature, with_advice, Advice, Advisor, Packet, CONTEXT_MAX_BYTES};
use crate::json::{parse, Value};
use crate::run::{read_run_input, RunMode};

fn object(text: &str) -> crate::json::Object {
    match parse(text).expect("JSON") {
        Value::Obj(object) => object,
        other => panic!("{other:?}"),
    }
}

fn read(advisor: &str) -> Result<Option<Advisor>, crate::error::GatewayError> {
    read_advisor(&object(&format!(r#"{{"advisor":{advisor}}}"#)), RunMode::Write)
}

#[test]
fn an_advisor_names_its_account_and_model_and_has_defaults_for_the_rest() {
    let advisor = read(r#"{"client":"claude","model":"claude-opus-5-5"}"#).expect("read").expect("an advisor");
    assert_eq!(advisor, Advisor { client: "claude".into(), model: "claude-opus-5-5".into(), effort: "low".into(), max_output_tokens: 600 });
    let personal = read(r#"{"client":"claude-personal","model":"m","effort":"medium","max_output_tokens":900}"#).expect("read").expect("an advisor");
    assert_eq!((personal.client.as_str(), personal.effort.as_str(), personal.max_output_tokens), ("claude-personal", "medium", 900));
    assert_eq!(advisor.to_json().as_object().and_then(|object| object.get("max_output_tokens")), Some(&Value::Num(600.0)));
    assert_eq!(read_advisor(&object("{}"), RunMode::Write), Ok(None));
}

#[test]
fn an_advisor_with_no_account_or_a_client_that_cannot_advise_or_a_malformed_member_is_refused() {
    for missing in [r#"{"model":"m"}"#, r#"{"client":"claude-work","model":"m"}"#, r#"{"client":7,"model":"m"}"#] {
        assert_eq!(read(missing).expect_err("refused").code, "advisor-needs-account", "{missing}");
    }
    let codex = read(r#"{"client":"codex","model":"m"}"#).expect_err("refused");
    assert_eq!(codex.code, "invalid-input");
    assert!(codex.message.contains("only Claude Code"), "{}", codex.message);
    for bad in [
        r#""claude""#,
        r#"{"client":"claude"}"#,
        r#"{"client":"claude","model":""}"#,
        r#"{"client":"claude","model":"m","effort":""}"#,
        r#"{"client":"claude","model":"m","effort":3}"#,
        r#"{"client":"claude","model":"m","max_output_tokens":10}"#,
        r#"{"client":"claude","model":"m","max_output_tokens":5000}"#,
        r#"{"client":"claude","model":"m","max_output_tokens":600.5}"#,
        r#"{"client":"claude","model":"m","max_output_tokens":"600"}"#,
        r#"{"client":"claude","model":"m","tools":[]}"#,
    ] {
        assert_eq!(read(bad).expect_err("refused").code, "invalid-input", "{bad}");
    }
}

#[test]
fn an_advisor_is_for_writing_runs_and_is_part_of_the_input_the_run_records() {
    let read_only = r#"{"workflow":"w","client":"claude","model":"claude-sonnet-5-5","mode":"read-only","prompt":"p","advisor":{"client":"claude","model":"m"}}"#;
    let error = read_run_input(&parse(read_only).expect("JSON")).expect_err("refused");
    assert!(error.message.contains("writing runs only"), "{}", error.message);
    let writing = r#"{"workflow":"w","client":"claude","model":"claude-sonnet-5-5","mode":"write","prompt":"p","repo":"/r","base":"main","check":"c","advisor":{"client":"claude","model":"m"}}"#;
    let input = read_run_input(&parse(writing).expect("JSON")).expect("read");
    assert_eq!(input.advisor.as_ref().map(|advisor| advisor.model.as_str()), Some("m"));
    assert!(crate::run::input_json(&input).as_object().is_some_and(|object| object.get("advisor").is_some()));
}

#[test]
fn advice_leads_a_prompt_under_its_own_heading_and_an_absent_one_changes_nothing() {
    assert_eq!(with_advice("the prompt", None), "the prompt");
    let led = with_advice("the prompt", Some("1. do it"));
    assert!(led.starts_with("## Advice for this round") && led.contains("1. do it") && led.ends_with("the prompt"), "{led}");
    let advice = Advice { round: 2, path: "/p".into(), text: "t".into(), cost_usd: 0.5 };
    assert_eq!(advice.to_json().as_object().and_then(|object| object.get("round")), Some(&Value::Num(2.0)));
}

#[test]
fn repeated_error_lines_are_shown_once_but_the_structure_around_them_stays() {
    let errors = "error: a\n  |\nerror: a\n  |\nerror: b\n --> src/x.rs:1:1\n --> src/x.rs:1:1\n";
    assert_eq!(dedupe(errors), "error: a\n  |\n  |\nerror: b\n --> src/x.rs:1:1");
}

const DIFF: &str = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\n+newer\ndiff --git a/src/b.rs b/src/b.rs\n+only b\n";

#[test]
fn the_diff_stat_counts_each_file_and_the_hunks_are_those_of_the_files_the_errors_name() {
    assert_eq!(diff_stat(DIFF), "src/a.rs | +2 -1\nsrc/b.rs | +1 -0\n2 file(s) changed");
    assert_eq!(diff_stat(""), "0 file(s) changed");
    let hunks = hunks_named(DIFF, "error\n --> src/a.rs:1:1\n");
    assert!(hunks.contains("+newer") && !hunks.contains("only b"), "{hunks}");
    assert_eq!(hunks_named(DIFF, "nothing named"), "");
    // A "diff --git" that is not at the start of a line is no file boundary, and a header with no `b/` names no file.
    assert_eq!(hunks_named("+see diff --git a/x b/x in text\n", "x"), "");
    assert_eq!(hunks_named("diff --git weird\n+x\n", "weird"), "");
}

fn packet<'a>(task: &'a str, errors: &'a str, diff: &'a str, previous: Option<&'a str>) -> Packet<'a> {
    Packet { task, stage: Some("compile"), command: "cargo check", exit_code: 101, errors, diff, previous }
}

#[test]
fn the_packet_has_the_task_the_stage_the_errors_the_stat_the_named_hunks_and_the_previous_advice_and_never_outgrows_its_cap() {
    let text = context(&packet("the task", "error: a\n --> src/a.rs:1:1\nerror: a\n", DIFF, Some("1. earlier")));
    for part in ["the task", "stage `compile`", "`cargo check` exited 101", "src/a.rs:1:1", "src/b.rs | +1 -0", "+newer", "1. earlier"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("only b") && text.matches("error: a").count() == 1, "{text}");
    let none = Packet { stage: None, ..packet("t", "error: x\n", "", None) };
    let plain = context(&none);
    assert!(!plain.contains("stage `") && !plain.contains("previous advice"), "{plain}");
    // Whatever the parts are, the whole is held to the cap, on a character boundary.
    let big = "é".repeat(40_000);
    let lines: String = (0..4_000).map(|n| format!("error: line {n} src/a.rs\n")).collect();
    let huge = context(&packet(&big, &lines, &format!("diff --git a/src/a.rs b/src/a.rs\n{big}\n"), Some(&big)));
    assert!(huge.len() <= CONTEXT_MAX_BYTES, "{}", huge.len());
    // Wide characters in the task and the errors push the packet past the cap, wherever the cut then falls.
    for extra in 0..3 {
        let wide = "é".repeat(2_990 + extra);
        let text = context(&packet(&wide, &"€".repeat(3_500), "", Some(&"€".repeat(1_000))));
        assert!(text.len() <= CONTEXT_MAX_BYTES && text.starts_with("# Task"));
    }
}

#[test]
fn the_prompt_says_what_the_advisor_is_and_may_not_do_and_carries_the_packet() {
    let text = prompt("THE PACKET", 600);
    assert!(text.contains("no tools") && text.contains("numbered list") && text.contains("At most 600 tokens") && text.ends_with("THE PACKET"), "{text}");
}

#[test]
fn two_failures_with_the_same_errors_have_one_signature_whatever_their_timings_colours_and_spacing() {
    let first = signature(Some("test"), "test a ... FAILED (0.31s)\n  error:   boom\nfinished in 12ms\n");
    let second = signature(Some("test"), "\u{1b}[31merror: boom\u{1b}[0m\ntest a ... FAILED (4.5s)\nfinished in 7ms\n\n");
    assert_eq!(first, second);
    assert_ne!(first, signature(Some("compile"), "test a ... FAILED (0.31s)\n  error:   boom\nfinished in 12ms\n"));
    assert_ne!(first, signature(Some("test"), "test a ... FAILED (0.31s)\n  error: bang\n"));
    // Words that merely end in `s` are not timings, nor is a bare unit.
    assert_ne!(signature(None, "error in tests\n"), signature(None, "error in <time>\n"));
    assert_ne!(signature(None, "s\n"), signature(None, "<time>\n"));
    assert_eq!(signature(None, "\u{1b}[0m\u{1b}[1\n").1.len(), 0);
}
