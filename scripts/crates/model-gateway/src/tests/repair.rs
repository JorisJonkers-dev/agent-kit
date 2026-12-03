//! Tests for the repair loop's pure parts: its input, its settings, what is transient, what a model is shown.

use crate::json::parse;
use crate::repair::*;
use crate::run::RunClient;

fn read(text: &str) -> Result<Option<Repair>, String> {
    read_repair(parse(text).expect("JSON").as_object().expect("an object")).map_err(|error| error.message)
}

#[test]
fn a_run_without_repair_repairs_nothing_and_one_with_it_names_its_rounds_and_reasons() {
    assert_eq!(read("{}"), Ok(None));
    assert_eq!(read(r#"{"repair":{"max_rounds":2}}"#), Ok(Some(Repair { max_rounds: 2, on_check_failed: true, on_transient: true })));
    assert_eq!(read(r#"{"repair":{"max_rounds":1,"on":["transient"]}}"#), Ok(Some(Repair { max_rounds: 1, on_check_failed: false, on_transient: true })));
    for bad in [r#"{"repair":3}"#, r#"{"repair":{}}"#, r#"{"repair":{"max_rounds":0}}"#, r#"{"repair":{"max_rounds":1.5}}"#, r#"{"repair":{"max_rounds":1,"on":[]}}"#, r#"{"repair":{"max_rounds":1,"on":["flaky"]}}"#, r#"{"repair":{"max_rounds":1,"extra":1}}"#] {
        assert!(read(bad).expect_err(bad).starts_with("repair must be"), "{bad}");
    }
}

#[test]
fn the_rounds_a_run_asks_for_are_held_to_the_cap() {
    let settings = RepairSettings::default();
    let asked = Repair { max_rounds: 9, on_check_failed: true, on_transient: true };
    assert_eq!(asked.limit(&settings), (5, true));
    assert_eq!(Repair { max_rounds: 3, ..asked }.limit(&settings), (3, false));
}

#[test]
fn settings_merge_over_the_defaults_and_refuse_what_they_do_not_know() {
    let merged = merge(&RepairSettings::default(), parse(r#"{"max_rounds_cap":2,"backoff_s":1}"#).ok().as_ref()).expect("merged");
    assert_eq!(merged, RepairSettings { max_rounds_cap: 2, backoff_s: 1.0, backoff_max_s: 60.0, total_budget_s: 3600.0 });
    assert_eq!(merge(&RepairSettings::default(), parse(r#"{"total_budget_s":120}"#).ok().as_ref()).expect("merged").total_budget_s, 120.0);
    assert!(merge(&RepairSettings::default(), parse(r#"{"total_budget_s":0}"#).ok().as_ref()).is_err());
    assert!(merge(&RepairSettings::default(), parse(r#"{"rounds":1}"#).ok().as_ref()).is_err());
    assert!(merge(&RepairSettings::default(), parse(r#"{"max_rounds_cap":1.5}"#).ok().as_ref()).is_err());
    assert!(merge(&RepairSettings::default(), parse(r#"{"backoff_s":-1}"#).ok().as_ref()).is_err());
}

#[test]
fn the_backoff_doubles_up_to_its_longest() {
    let settings = RepairSettings { max_rounds_cap: 5, backoff_s: 5.0, backoff_max_s: 12.0, total_budget_s: 3600.0 };
    assert_eq!((settings.backoff_ms(1), settings.backoff_ms(2), settings.backoff_ms(3)), (5_000, 10_000, 12_000));
}

#[test]
fn only_the_clients_that_can_continue_a_session_resume() {
    let resumable: Vec<&str> = RunClient::ALL.into_iter().filter(|client| can_resume(*client)).map(RunClient::as_str).collect();
    assert_eq!(resumable, vec!["claude", "opencode", "codex", "claude-personal"]);
    assert!(!can_resume(RunClient::Vibe) && !can_resume(RunClient::Agy) && !can_resume(RunClient::Hermes));
    assert_eq!(resumable.len(), 4);
}

#[test]
fn a_dropped_run_is_transient_and_a_timeout_a_cancel_or_a_refusal_is_not() {
    assert!(is_transient(Some("exit-2"), "Error: 502 Bad Gateway\n", None));
    assert!(is_transient(Some("exit-1"), "read tcp: connection reset by peer", None));
    assert!(is_transient(Some("client-error"), "", Some(("upstream failed", Some(503.0)))));
    assert!(is_transient(Some("exit-2"), "", Some(("socket hang up", None))));
    assert!(!is_transient(Some("exit-2"), "SyntaxError: unexpected token", None));
    assert!(!is_transient(Some("timeout"), "502 Bad Gateway", None));
    assert!(!is_transient(Some("cancelled"), "connection reset", None));
    assert!(!is_transient(Some("rate-limited"), "503", None));
    assert!(!is_transient(None, "502 Bad Gateway", None));
    // A stall is a dropped provider call whatever the client managed to say before it went quiet.
    assert!(is_transient(Some("stalled"), "", None));
    assert!(is_transient(Some("stalled"), "the client's own last words", None));
}

#[test]
fn a_model_is_shown_the_error_lines_of_a_check_with_what_continues_them() {
    let output = "   Compiling x v0.1.0\nerror[E0308]: mismatched types\n --> src/lib.rs:3:5\n  |\n3 |     1\n  |     ^ expected `()`\n\nwarning: unused variable\nfinished\nthread 'a' panicked at src/lib.rs:9\n";
    let shown = error_lines(output);
    assert!(shown.contains("error[E0308]: mismatched types") && shown.contains("--> src/lib.rs:3:5") && shown.contains("^ expected"), "{shown}");
    assert!(shown.contains("panicked") && !shown.contains("Compiling") && !shown.contains("finished"), "{shown}");
    // An output with no error line is shown by its tail.
    assert_eq!(error_lines("all\nquiet\n"), "all\nquiet");
    assert!(error_lines(&"error: x\n".repeat(5_000)).chars().count() <= 8_000);
}

#[test]
fn the_prompts_carry_the_errors_the_task_the_diff_and_what_happened() {
    let files = vec!["a.rs".to_string()];
    let brief = Brief { task: "do it", stage: Some("compile"), command: "cargo check", exit_code: 101, errors: "error: boom", files: &files };
    let resume = resume_after_check(&brief);
    assert!(resume.contains("stage `compile`") && resume.contains("`cargo check` exited 101") && resume.contains("error: boom") && resume.contains("a.rs"), "{resume}");
    assert!(resume_after_drop("502").contains("continuing an interrupted turn"));
    let fresh = new_session("do it", "+added", &failed_check(&brief));
    assert!(fresh.starts_with("do it") && fresh.contains("error: boom") && fresh.contains("+added") && fresh.contains("```diff"), "{fresh}");
    assert!(new_session("t", "d", &dropped_run("reset")).contains("interrupted before it finished (reset)"));
    // A round after a delegate that changed nothing has no errors to show, only that nothing was done.
    assert_eq!(resume_after_no_changes(), "You ended without changing any file, so nothing was done. The task needs changes to the files: do it now, then end.");
    assert!(new_session("do it", "", &untouched_run()).contains("It ended without changing any file, so nothing was done."));
}

#[test]
fn the_report_lists_each_round_and_why_the_loop_stopped() {
    let round = RoundRecord { round: 1, reason: "check-failed", via: Via::Resumed, session_id: Some("s".into()), waited_s: None, check_exit_code: Some(1), failed_stage: Some("test".into()), check_output_path: None, cost_usd: 0.5, delegate_reason: None, resume_refused: None };
    let report = RepairReport { max_rounds: 2, capped: true, rounds: vec![round], stopped: Some("max-rounds"), advice: Vec::new() };
    assert_eq!(
        crate::json::compact(&report.to_json()),
        r#"{"max_rounds":2,"rounds":[{"round":1,"reason":"check-failed","via":"resumed","check_exit_code":1,"cost_usd":0.5,"session_id":"s","failed_stage":"test"}],"capped":true,"stopped":"max-rounds"}"#
    );
}

#[test]
fn the_warnings_of_every_launch_are_kept_once_in_the_order_they_were_said() {
    let mut all = vec!["a".to_string()];
    crate::run_command::remember_warnings(&mut all, &["b".to_string(), "a".to_string()]);
    crate::run_command::remember_warnings(&mut all, &["c".to_string(), "b".to_string()]);
    assert_eq!(all, ["a", "b", "c"]);
}

#[test]
fn a_repair_is_written_back_with_the_reasons_it_asked_for() {
    let on = |on_check_failed, on_transient| crate::json::compact(&Repair { max_rounds: 2, on_check_failed, on_transient }.to_json());
    assert_eq!(on(true, false), r#"{"max_rounds":2,"on":["check-failed"]}"#);
    assert_eq!(on(false, true), r#"{"max_rounds":2,"on":["transient"]}"#);
    assert_eq!(on(true, true), r#"{"max_rounds":2,"on":["check-failed","transient"]}"#);
}

#[test]
fn an_error_status_below_500_is_not_a_transient_failure_unless_the_text_says_so() {
    assert!(!is_transient(Some("exit-1"), "", Some(("bad request", Some(400.0)))));
    assert!(is_transient(Some("exit-1"), "", Some(("bad request", Some(503.0)))));
    assert!(is_transient(Some("exit-1"), "", Some(("the upstream is overloaded", Some(400.0)))));
}

#[test]
fn a_repair_prompt_names_the_staged_files_and_says_nothing_when_there_are_none() {
    assert_eq!(staged_note(&[]), "");
    assert_eq!(staged_note(&["a.rs".to_string(), "b.rs".to_string()]), "\n\nYour change so far is in the working directory and staged (a.rs, b.rs).");
}

#[test]
fn a_status_from_the_providers_edge_is_transient_through_the_cloudflare_five_twenty_fours() {
    // The edge answered, not the model: 500 to 599 are transient, Cloudflare's 520 to 524 among them, whether the
    // client reported the status as a number or only said it in its error.
    for status in [500i32, 502, 503, 504, 520, 521, 522, 523, 524, 529] {
        assert!(is_transient(Some("exit-2"), &format!("Error: Status {status}\n"), None), "{status}");
        assert!(is_transient(Some("exit-1"), "", Some(("Error: Status", Some(f64::from(status))))), "{status}");
    }
    assert!(is_transient(Some("client-error"), "the model proxy answered status code: 520", None));
    // A longer number that begins with the same digits names no status.
    assert!(!is_transient(Some("exit-2"), "HTTP 5240 ok\n", None));
}
