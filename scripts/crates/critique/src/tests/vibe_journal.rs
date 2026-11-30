//! What the Vibe client reads of the output its launch prints: one journal entry per line (`--output streaming`), and
//! the JSON array older runs printed. The entries are invented; their shape is a real Vibe 3.1.5 run's.

use super::vibe_client::{asked_files_for, exit, fake_runtime, vibe_config, FakeProcess};
use crate::clients::{ModelAnswer, ModelQuestion};
use crate::critic_tools::ToolCall;
use crate::triage::{TriageSignal, FAILED, LOW_RISK, RISKY};
use crate::triage_command::answered;
use crate::vibe_client::{vibe_ask, vibe_message, ExpectedConfig, VibeMessage, VibeRun};
use crate::vibe_search::{search_failure, tool_calls};
use model_gateway::json::parse;
use model_gateway::launchers::{launcher, LaunchPaths, LaunchRequest};
use model_gateway::ports::ProcessResult;
use model_gateway::run::RunClient;

const ISOLATED: &str = r#"{"config":{"enable_mcp":false,"enabled_tools":["read_file","packet_grep","packet_list","packet_symbol"],"include_project_context":false,"outside_workdir":"deny"}}"#;

const UNFINISHED: &str = r#""generationStatus":"in_progress""#;
const COMMITTED: &str = r#""generationStatus":"completed","outcome":{"type":"committed"}"#;

/// One message entry as Vibe 3.1.5 prints it, with `status` as the entry's status and outcome fields.
fn message(id: &str, role: &str, text: &str, status: &str) -> String {
    format!(
        r#"{{"id":"{id}","sessionId":"s-1","turnId":"t-1","inputEntryId":"in-1","createdAt":"2026-01-02T03:04:05Z","updatedAt":"2026-01-02T03:04:06Z",{status},"relatedEntryId":null,"type":"message","role":"{role}","content":[{{"type":"text","text":"{text}"}}],"source":"turn","userDisplayContent":null}}"#
    )
}

/// A message of the older arrays: no id, no status, no outcome.
fn bare(role: &str, text: &str) -> String {
    format!(r#"{{"type":"message","role":"{role}","content":[{{"text":"{text}"}}]}}"#)
}

/// One tool call as Vibe 3.1.5 prints it: an `effect` entry with the call's detail and state.
fn effect(id: &str, tool: &str, state_status: &str) -> String {
    format!(
        r#"{{"id":"{id}","sessionId":"s-1","turnId":"t-1","inputEntryId":"in-1","createdAt":"2026-01-02T03:04:07Z","updatedAt":"2026-01-02T03:04:08Z","generationStatus":"completed","relatedEntryId":"m-2","type":"effect","title":"{tool}","toolCallId":"call-{id}","detail":{{"toolName":"{tool}","display":{{}},"kind":"read","input":{{"path":"a.txt"}}}},"state":{{"status":"{state_status}","outputText":"contents","approvalType":"auto","display":{{}},"durationMs":12,"output":{{}},"approvalSource":"policy","decision":"allow"}}}}"#
    )
}

/// The four lines of a real run: the prompt, text before a call, the call, the answer.
fn run_lines(answer: &str) -> Vec<String> {
    vec![
        message("m-1", "user", "is this risky?", COMMITTED),
        message("m-2", "assistant", "I will read the diff", COMMITTED),
        effect("e-3", "file_system.read_file", "completed"),
        message("m-4", "assistant", answer, COMMITTED),
    ]
}

fn stream(lines: &[String]) -> String {
    format!("{}\n", lines.join("\n"))
}

fn array(lines: &[String]) -> String {
    format!("[{}]", lines.join(","))
}

fn vibe_run(stdout: &str) -> VibeRun {
    VibeRun {
        exit_code: 0,
        expected: ExpectedConfig::Off,
        stdout: stdout.to_string(),
        stderr: String::new(),
        exported: parse(ISOLATED).ok(),
        timed_out: false,
        timeout_s: 120.0,
        cost_usd: Some(0.5),
        vibe_cost_usd: Some(0.5),
    }
}

/// The text the run answers with, or the failure it reports.
fn read(stdout: &str) -> Result<String, String> {
    match vibe_message(&vibe_run(stdout)) {
        VibeMessage::Ok { text, .. } => Ok(text),
        VibeMessage::Failed { failure, detail, .. } => {
            assert_eq!(detail, "stdout is not a Vibe journal with an assistant message");
            Err(failure)
        }
    }
}

fn answer(text: &str) -> Result<String, String> {
    Ok(text.to_string())
}

fn not_a_journal() -> Result<String, String> {
    Err("unparseable-output".to_string())
}

#[test]
fn the_launch_prints_a_format_the_reader_reads() {
    let request = LaunchRequest { model: "m".to_string(), time_limit_s: 60.0, max_price_usd: Some(1.0), mode: None, provider: None, effort: None };
    let paths = LaunchPaths { export_dir: "/e".to_string(), prompt_path: "/p.md".to_string(), work_dir: "/w".to_string(), ..LaunchPaths::default() };
    let command = (launcher(RunClient::Vibe).command)("vibe", &request, &paths, "", None);
    let at = command.args.iter().position(|arg| arg == "--output").expect("the launch names an output format");
    let printed = match command.args[at + 1].as_str() {
        "streaming" => stream(&run_lines("the answer")),
        "json" => array(&run_lines("the answer")),
        other => panic!("the launch prints --output {other}, which the reader has not been taught"),
    };
    assert_eq!(read(&printed), answer("the answer"));
}

#[test]
fn every_shape_of_output_has_a_defined_result() {
    let lines = run_lines("the answer");
    let cases: Vec<(&str, String, Result<String, String>)> = vec![
        ("lines, final newline", stream(&lines), answer("the answer")),
        ("lines, no final newline", lines.join("\n"), answer("the answer")),
        ("lines, CRLF", lines.join("\r\n") + "\r\n", answer("the answer")),
        ("lines, blank lines", format!("\n{}\n\n{}\n  \n{}\n{}\n\n", lines[0], lines[1], lines[2], lines[3]), answer("the answer")),
        ("one object on one line", message("m-1", "assistant", "alone", COMMITTED), answer("alone")),
        ("array on one line", array(&lines), answer("the answer")),
        ("array over many lines", format!("[\n{}\n]\n", lines.join(",\n")), answer("the answer")),
        ("array with a non-object entry", array(&["5".to_string(), lines[3].clone()]), answer("the answer")),
        ("empty array", "[]".to_string(), not_a_journal()),
        ("a line that is not an object", format!("{}\n5\n{}\n", lines[1], lines[3]), not_a_journal()),
        ("a line that is an array", format!("{}\n[1]\n", lines[3]), not_a_journal()),
        ("a damaged last line", format!("{}\n{}\n{{\"id\":\"m-5\",\"type\":\"mess\n", lines[1], lines[3]), not_a_journal()),
        ("a damaged first line", format!("{{\"id\":\n{}\n", lines[3]), not_a_journal()),
        ("an array then lines", format!("{}\n{}\n", array(&lines), lines[3]), not_a_journal()),
        ("lines then an array", format!("{}\n{}\n", lines[3], array(&lines)), not_a_journal()),
        ("text around the lines", format!("starting\n{}\n", lines[3]), not_a_journal()),
        ("an object cut across lines", format!("{}\n", lines[3].replace(",\"role\"", ",\n\"role\"")), not_a_journal()),
        ("not json", "not json".to_string(), not_a_journal()),
    ];
    for (name, stdout, expected) in cases {
        assert_eq!(read(&stdout), expected, "{name}");
    }
}

#[test]
fn only_a_finished_last_assistant_message_is_the_answer() {
    let early = message("m-2", "assistant", "I will read the diff", COMMITTED);
    let tool = effect("e-3", "file_system.read_file", "completed");
    let user = message("m-1", "user", "is this risky?", COMMITTED);
    let last = |status: &str| message("m-4", "assistant", "yes", status);
    let cases: Vec<(&str, Vec<String>, Result<String, String>)> = vec![
        ("unfinished last message", vec![early.clone(), tool.clone(), last(UNFINISHED)], not_a_journal()),
        ("failed last message", vec![early.clone(), last(r#""generationStatus":"failed""#)], not_a_journal()),
        (
            "discarded draft last",
            vec![early.clone(), last(r#""generationStatus":"completed","outcome":{"type":"discarded","cause":"hook"}"#)],
            not_a_journal(),
        ),
        (
            "interrupted answer last",
            vec![early.clone(), last(r#""generationStatus":"completed","outcome":{"type":"discarded","cause":"interrupt"}"#)],
            not_a_journal(),
        ),
        ("an unknown outcome last", vec![last(r#""generationStatus":"completed","outcome":{"type":"other"}"#)], not_a_journal()),
        ("a finished message without an outcome", vec![last(r#""generationStatus":"completed""#)], answer("yes")),
        ("no status, no outcome (older array)", vec![bare("user", "q"), bare("assistant", "yes")], answer("yes")),
        ("only the early message, then a call", vec![early.clone(), tool.clone()], not_a_journal()),
        ("a user message after the answer", vec![last(COMMITTED), user.clone()], not_a_journal()),
        ("a call after the answer", vec![last(COMMITTED), tool.clone()], not_a_journal()),
        ("no assistant message", vec![user, tool], not_a_journal()),
        (
            "a reasoning entry after the answer",
            vec![last(COMMITTED), r#"{"id":"r-1","type":"reasoning","generationStatus":"completed"}"#.to_string()],
            answer("yes"),
        ),
    ];
    for (name, entries, expected) in cases {
        assert_eq!(read(&stream(&entries)), expected, "{name} as lines");
        assert_eq!(read(&array(&entries)), expected, "{name} as an array");
    }
}

#[test]
fn an_entry_printed_again_counts_once_in_its_last_version() {
    let draft = message("m-4", "assistant", "ye", UNFINISHED);
    let done = message("m-4", "assistant", "yes", COMMITTED);
    let early = message("m-2", "assistant", "I will read the diff", COMMITTED);
    let tool = effect("e-3", "file_system.read_file", "completed");
    // The unfinished version first, the finished one after: the finished one is the entry.
    assert_eq!(read(&stream(&[early.clone(), tool.clone(), draft.clone(), done.clone()])), answer("yes"));
    // The finished version first, a later unfinished one after: the later version is the entry, so no answer.
    assert_eq!(read(&stream(&[early.clone(), tool.clone(), done.clone(), draft])), not_a_journal());
    // An entry stays where it was first printed, so an early message printed again after the answer never replaces it.
    let again = message("m-2", "assistant", "no", COMMITTED);
    assert_eq!(read(&stream(&[early.clone(), tool.clone(), done.clone(), again.clone()])), answer("yes"));
    assert_eq!(read(&array(&[early.clone(), tool.clone(), done, again.clone()])), answer("yes"));
    // Nor does it pass for an answer that was never printed.
    assert_eq!(read(&stream(&[early, tool, again])), not_a_journal());
}

#[test]
fn tool_calls_and_search_failures_read_the_real_effect_format_and_count_each_call_once() {
    let journal = stream(&[
        message("m-2", "assistant", "I will search", COMMITTED),
        effect("e-3", "file_system.read_file", "completed"),
        effect("e-4", "mcp_packet.grep", "completed"),
        effect("e-5", "mcp_packet.list", "failed"),
        effect("e-5", "mcp_packet.list", "failed"),
        message("m-6", "assistant", "done", COMMITTED),
    ]);
    let call = |tool: &str, status: &str| ToolCall { tool: tool.to_string(), status: status.to_string(), code: None };
    assert_eq!(
        tool_calls(&journal),
        [call("file_system.read_file", "completed"), call("mcp_packet.grep", "completed"), call("mcp_packet.list", "failed")]
    );
    let failure = search_failure(&journal).expect("a search failed");
    assert!(failure.starts_with("1 of 2 search calls failed, the first with undefined"), "{failure}");
    // An entry printed first as running and again as finished is one call, in its last state.
    let running = effect("e-7", "mcp_packet.grep", "running");
    let finished = effect("e-7", "mcp_packet.grep", "completed");
    assert_eq!(tool_calls(&stream(&[running, finished])), [call("mcp_packet.grep", "completed")]);
    // Output that is not a journal records no calls.
    assert_eq!(tool_calls(&format!("{}\nnot json\n", effect("e-3", "x.y", "completed"))), []);
    assert_eq!(search_failure(&format!("{}\nnot json\n", effect("e-3", "mcp_packet.grep", "failed"))), None);
}

/// What triage decides from what the launch printed, through the real launch path with a fake `vibe`.
fn triaged(stdout: &str) -> (&'static str, TriageSignal) {
    let files = asked_files_for("is this risky?", ISOLATED);
    let process = FakeProcess::answering(ProcessResult { stdout: stdout.to_string(), ..exit(0) });
    let runtime = fake_runtime(&files, &process, &[("HOME", "/home/owner")]);
    let question = ModelQuestion {
        work_dir: "/packet".to_string(),
        prompt_path: "/packet/prompt.md".to_string(),
        output_dir: "/packet".to_string(),
        max_price_usd: 1.0,
        time_limit_s: 120.0,
    };
    let report = vibe_ask(&runtime, &question, &vibe_config()).expect("the launch ran");
    if let ModelAnswer::Failed { failure, .. } = &report.answer {
        assert_eq!(failure, "unparseable-output");
    }
    let decided = answered(&report);
    (decided.decision, decided.signal)
}

#[test]
fn triage_reads_yes_and_no_from_the_launch_output_and_stays_risky_after_damage() {
    let model = |answer| TriageSignal::Model { answer };
    assert_eq!(triaged(&stream(&run_lines("yes"))), (RISKY, model("yes")));
    assert_eq!(triaged(&stream(&run_lines("no"))), (LOW_RISK, model("no")));
    let mut damaged = stream(&run_lines("no"));
    damaged.push_str("{\"id\":\"m-5\",\"type\":\"mess\n");
    let mut unfinished = run_lines("no");
    unfinished.push(message("m-5", "assistant", "no", UNFINISHED));
    // An early "no" printed again after the final "yes" leaves the change risky.
    let mut reprinted = run_lines("yes");
    reprinted.push(message("m-2", "assistant", "no", COMMITTED));
    assert_eq!(triaged(&stream(&reprinted)), (RISKY, model("yes")));
    for (name, stdout) in [("damaged", damaged), ("unfinished", stream(&unfinished))] {
        let (decision, signal) = triaged(&stdout);
        assert_eq!(decision, RISKY, "{name}");
        match signal {
            TriageSignal::ModelUnavailable { reason, detail } => {
                assert_eq!(reason, FAILED, "{name}");
                assert!(detail.starts_with("unparseable-output: "), "{detail}");
            }
            other => panic!("{name}: not model-unavailable: {other:?}"),
        }
    }
}
