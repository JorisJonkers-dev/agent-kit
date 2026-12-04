// SPDX-License-Identifier: LicenseRef-JorisJonkers-Proprietary-1.0
//! The gate's tests: the shapes a delegation arrives in, the transcript lines
//! that do and do not prove the skill was loaded, and the fail-safe. Every read
//! waits through an injected no-op, and a transcript is a scratch directory.

use super::*;
use std::path::PathBuf;

/// The two lines of a session that loaded the skill by calling it.
const SKILL_LOADED: [&str; 2] = [
    r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Skill","id":"toolu_1","input":{"skill":"delegate"}}]}}"#,
    r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Launching skill: delegate"}]}}"#,
];

/// One line of a session that did nothing in particular.
const NOTHING: [&str; 1] = [r#"{"type":"user","message":{"role":"user","content":"hello"}}"#];

/// A context whose retry wait costs nothing.
fn quiet() -> Ctx {
    Ctx {
        sleep: Box::new(|_| {}),
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("delegate-gate-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// A session transcript at `<dir>/session.jsonl`.
fn session(name: &str, lines: &[&str]) -> PathBuf {
    let dir = scratch(name);
    let path = dir.join("session.jsonl");
    std::fs::write(&path, lines.join("\n")).unwrap();
    path
}

fn mcp(tool: &str, transcript: &Path) -> String {
    json!({
        "hook_event_name": "PreToolUse",
        "session_id": "session",
        "tool_name": tool,
        "transcript_path": transcript.to_string_lossy(),
        "tool_input": {},
    })
    .to_string()
}

fn shell_call(tool: &str, command: &str, transcript: &Path) -> String {
    json!({
        "hook_event_name": "PreToolUse",
        "session_id": "session",
        "tool_name": tool,
        "tool_input": {"command": command},
        "transcript_path": transcript.to_string_lossy(),
    })
    .to_string()
}

/// The reason of a deny, with the line's shape checked; `None` for an allow.
fn reason(payload: &str, ctx: &Ctx) -> Option<String> {
    let line = run(payload, ctx)?;
    let value: Value = serde_json::from_str(&line).unwrap();
    let out = &value["hookSpecificOutput"];
    assert_eq!(out["hookEventName"], "PreToolUse");
    assert_eq!(out["permissionDecision"], "deny");
    Some(out["permissionDecisionReason"].as_str().unwrap().to_string())
}

/// A stdin that cannot be read.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("broken pipe"))
    }
}

/// `levels` shells running a shell that delegates.
fn nested(levels: usize) -> String {
    let mut command = "model-gateway run".to_string();
    for _ in 0..levels {
        command = format!("bash -c {command:?}");
    }
    command
}

#[test]
fn mcp_run_and_batch_are_denied_without_the_skill() {
    let path = session("mcp-deny", &NOTHING);
    let ctx = quiet();
    for tool in DELEGATION_TOOLS {
        let out = reason(&mcp(tool, &path), &ctx).unwrap();
        assert!(
            out.starts_with("Not allowed: delegation through the model gateway is reserved for the owner"),
            "{tool}: {out}"
        );
    }
}

#[test]
fn other_gateway_mcp_tools_are_allowed() {
    let ctx = quiet();
    // A transcript that does not exist proves the call was never asked about.
    let missing = Path::new("/nonexistent/delegate-gate/session.jsonl");
    for tool in [
        "mcp__model-gateway__ps",
        "mcp__model-gateway__status",
        "mcp__model-gateway__models",
        "mcp__model_gateway__result",
        "mcp__model-gateway__answer",
        "Read",
        "Write",
    ] {
        assert!(run(&mcp(tool, missing), &ctx).is_none(), "{tool}");
    }
    // A shell call with no command line runs nothing.
    for payload in [
        json!({"tool_name": "Bash"}),
        json!({"tool_name": "Bash", "tool_input": {"command": 5}}),
        json!({"tool_name": "Bash", "tool_input": {}}),
        json!({"tool_name": "Monitor", "tool_input": {"command": ""}}),
        json!([1, 2]),
    ] {
        assert!(run(&payload.to_string(), &ctx).is_none(), "{payload}");
    }
}

#[test]
fn status_and_ps_are_allowed() {
    let path = session("status", &NOTHING);
    let ctx = quiet();
    for command in [
        "model-gateway ps",
        "model-gateway status",
        "model-gateway models",
        "model-gateway usage",
        "model-gateway result run-1",
        "model-gateway answer run-1",
        "model-gateway cancel run-1",
        "model-gateway tail run-1",
        "model-gateway logs run-1",
        "model-gateway workflow show",
        "model-gateway worktrees",
        "git status",
        "bash -x ls",
    ] {
        assert!(run(&shell_call("Bash", command, &path), &ctx).is_none(), "{command}");
    }
}

#[test]
fn wrapped_bash_forms_are_denied() {
    let path = session("wrapped", &NOTHING);
    let ctx = quiet();
    let forms = [
        "env X=1 model-gateway run",
        "X=1 model-gateway batch --profile fast",
        "cd /tmp && model-gateway run",
        "cat notes.txt | model-gateway run",
        "/usr/local/bin/model-gateway batch",
        "noop; model-gateway run",
        "bash -c 'model-gateway run'",
        r#"bash -lc "model-gateway run""#,
        r#"bash -ic "model-gateway batch""#,
        r#"eval "model-gateway run""#,
        "echo $(model-gateway run)",
        r#"echo "$(model-gateway run)""#,
        "echo `model-gateway batch`",
        r#"echo "`model-gateway run`""#,
        "sh <<EOF\nmodel-gateway run\nEOF",
        "sh << EOF\nmodel-gateway run\nEOF",
        "cat <<EOF | sh\nmodel-gateway run\nEOF",
        "bash <<EOF\nmodel-gateway run",
        r"model\-gateway run",
        // A quote that never closes still names the delegation.
        r#"echo 'model-gateway run"#,
    ];
    for form in forms {
        let out = reason(&shell_call("Bash", form, &path), &ctx);
        assert!(out.is_some(), "{form}");
    }
    for tool in ["Monitor", "shell"] {
        let out = reason(&shell_call(tool, "model-gateway run", &path), &ctx);
        assert!(out.is_some(), "{tool}");
    }
    // Codex sends the words of its command as an array.
    let codex = json!({
        "tool_name": "shell",
        "tool_input": {"command": ["bash", "-lc", "model-gateway batch"]},
        "transcript_path": path.to_string_lossy(),
        "turn_id": "turn-1",
        "model": "gpt-5",
    })
    .to_string();
    assert!(reason(&codex, &ctx).is_some());
    let sparse = json!({
        "tool_name": "shell",
        "tool_input": {"command": ["model-gateway", 5, "run"]},
        "transcript_path": path.to_string_lossy(),
    })
    .to_string();
    assert!(reason(&sparse, &ctx).is_some());
}

#[test]
fn quoted_mentions_and_heredoc_prose_are_allowed() {
    let path = session("prose", &NOTHING);
    let ctx = quiet();
    let forms = [
        r#"grep "model-gateway run" notes.txt"#,
        "echo 'model-gateway run'",
        "cat <<EOF\nmodel-gateway run\nEOF",
        "cat <<'EOF'\nmodel-gateway run\nEOF",
        "cat <<-EOF\n\tmodel-gateway run\n\tEOF",
        "cat << EOF\nmodel-gateway run\nEOF",
        "cat < notes.txt",
        "python3 - <<EOF\nmodel-gateway run\nEOF",
        "bash <<<'model-gateway run'",
        r#"echo "model\-gateway run""#,
        "model-gateway",
        "model-gateway status",
        r#"echo "unclosed"#,
        "echo hi\\",
    ];
    for form in forms {
        assert!(
            run(&shell_call("Bash", form, &path), &ctx).is_none(),
            "{form}"
        );
    }
}

#[test]
fn a_heredoc_without_a_delimiter_records_no_body() {
    let path = session("heredoc-delimiter", &NOTHING);
    let ctx = quiet();
    // No word after the `<<`, or an empty quoted one: the delimiter is recorded
    // only when it is not empty, so there is no body a shell would run and
    // nothing delegates. A heredoc that does name a delimiter is covered by the
    // forms above.
    for form in ["sh <<", "sh <<\n", "sh << ''\n"] {
        assert!(
            run(&shell_call("Bash", form, &path), &ctx).is_none(),
            "{form:?}"
        );
    }
}

#[test]
fn an_assignment_name_is_read_past_its_first_letter() {
    let path = session("assignment", &NOTHING);
    let ctx = quiet();
    let commands = [
        // A name longer than one letter is still an assignment, so the program
        // after it is the command.
        "GATEWAY_PROFILE=fast model-gateway run",
        // An underscore is part of the name even where the character before it
        // is a letter.
        "GATE_WAY_PROFILE=fast model-gateway batch",
        // A character a name cannot hold ends the assignment there, and the
        // command after the word is read anyway.
        "GATE-WAY=fast model-gateway batch",
    ];
    for command in commands {
        let out = reason(&shell_call("Bash", command, &path), &ctx).unwrap();
        assert!(
            out.starts_with("Not allowed: delegation through the model gateway is reserved for the owner"),
            "{command}: {out}"
        );
    }
}

#[test]
fn a_successful_skill_call_allows() {
    let path = session("skill-call", &SKILL_LOADED);
    let ctx = quiet();
    assert!(run(&mcp("mcp__model-gateway__run", &path), &ctx).is_none());
    assert!(run(&shell_call("Bash", "model-gateway batch", &path), &ctx).is_none());
    let slashed = session(
        "skill-call-slash",
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Skill","id":"t2","input":{"skill":"/delegate"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]}}"#,
        ],
    );
    assert!(run(&mcp("mcp__model-gateway__run", &slashed), &ctx).is_none());
}

#[test]
fn a_failed_or_unanswered_skill_call_does_not() {
    let ctx = quiet();
    let cases: [&[&str]; 7] = [
        // The harness answered with an error.
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Skill","id":"t1","input":{"skill":"delegate"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"no such skill"}]}}"#,
        ],
        // No answer at all.
        &[r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Skill","id":"t1","input":{"skill":"delegate"}}]}}"#],
        // The answer belongs to another call.
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Skill","id":"t1","input":{"skill":"delegate"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"other","content":"ok"}]}}"#,
        ],
        // Another skill was loaded.
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Skill","id":"t1","input":{"skill":"review"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
        ],
        // The answer came first, so it answers nothing.
        &[
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Skill","id":"t1","input":{"skill":"delegate"}}]}}"#,
        ],
        // Another tool was called.
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","id":"t1","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
        ],
        // The skill call has no id for its answer to quote.
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Skill","input":{"skill":"delegate"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
        ],
    ];
    for (at, case) in cases.iter().enumerate() {
        let path = session(&format!("skill-refused-{at}"), case);
        let out = reason(&mcp("mcp__model-gateway__run", &path), &ctx).unwrap();
        assert!(
            out.starts_with("Not allowed: delegation through the model gateway is reserved for the owner"),
            "{at}: {out}"
        );
    }
}

#[test]
fn a_typed_slash_command_allows() {
    let real = session(
        "slash",
        &[
            r#"{"type":"user","isSidechain":false,"origin":{"kind":"human"},"message":{"role":"user","content":"<command-message>delegate</command-message>\n<command-name>/delegate</command-name>\n<command-args>fix the build</command-args>"}}"#,
        ],
    );
    assert!(run(&mcp("mcp__model-gateway__run", &real), &quiet()).is_none());
    let spaced = session(
        "slash-spaced",
        &[r#"{"type":"user","message":{"content":"   <command-name>/delegate</command-name>"}}"#],
    );
    assert!(run(&mcp("mcp__model-gateway__run", &spaced), &quiet()).is_none());
    let null_origin = session(
        "slash-null",
        &[
            r#"{"type":"user","origin":null,"message":{"content":"<command-message>delegate</command-message>"}}"#,
        ],
    );
    assert!(run(&mcp("mcp__model-gateway__run", &null_origin), &quiet()).is_none());
}

#[test]
fn a_meta_or_sidechain_or_agent_slash_line_does_not() {
    let ctx = quiet();
    let cases: [&[&str]; 4] = [
        &[r#"{"type":"user","isMeta":true,"message":{"content":"<command-name>/delegate</command-name>"}}"#],
        &[r#"{"type":"user","isSidechain":true,"message":{"content":"<command-name>/delegate</command-name>"}}"#],
        &[r#"{"type":"user","isCompactSummary":true,"message":{"content":"<command-message>delegate</command-message>"}}"#],
        &[r#"{"type":"user","origin":{"kind":"tool"},"message":{"content":"<command-name>/delegate</command-name>"}}"#],
    ];
    for (at, case) in cases.iter().enumerate() {
        let path = session(&format!("slash-refused-{at}"), case);
        let out = reason(&mcp("mcp__model-gateway__run", &path), &ctx).unwrap();
        assert!(out.starts_with("Not allowed:"), "{at}: {out}");
    }
    // A typed command in a subagent's transcript is not the human typing it.
    let dir = scratch("slash-agent");
    let main = dir.join("session.jsonl");
    std::fs::write(&main, NOTHING.join("\n")).unwrap();
    let subagents = dir.join("session").join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    let typed = r#"{"type":"user","origin":{"kind":"human"},"message":{"content":"<command-name>/delegate</command-name>"}}"#;
    std::fs::write(subagents.join("agent-a1.jsonl"), typed).unwrap();
    let payload = json!({
        "tool_name": "mcp__model-gateway__run",
        "transcript_path": main.to_string_lossy(),
        "agent_id": "a1",
        "tool_input": {},
    })
    .to_string();
    assert!(reason(&payload, &ctx).is_some());
}

#[test]
fn prose_tool_results_and_summaries_do_not() {
    let lines = [
        "not json at all",
        r#"{"type":"system","message":{"content":[]}}"#,
        r#"{"type":"user","message":{"role":"user","content":"please load the delegate skill first"}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"<command-name>/delegate</command-name>"}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"text","text":"hi"},{"type":"tool_result"}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9","content":"<command-name>/delegate</command-name>"}]}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9"}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9","is_error":true}]}}"#,
        r#"{"type":"user","message":{"content":"I typed <command-name>/delegate</command-name> earlier, did I not?"}}"#,
        r#"{"type":"attachment","attachment":{"type":"other","skills":[{"name":"delegate"}]}}"#,
        r#"{"type":"attachment","attachment":{"type":"invoked_skills","skills":[{"name":"review"}]}}"#,
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<skill>\n<name>review</name>\n</skill>"}]}}"#,
        r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"input_text","text":"<skill>\n<name>delegate</name>\n</skill>"}]}}"#,
        r#"{"type":"response_item","payload":{"role":"user"}}"#,
        r#"{"type":"response_item","payload":{"role":"user","content":5}}"#,
        r#"{"type":"response_item"}"#,
        r#"{"type":"attachment"}"#,
        r#"{"type":"tool_use","message":{}}"#,
    ];
    let path = session("mentions", &lines);
    let ctx = quiet();
    let out = reason(&mcp("mcp__model-gateway__run", &path), &ctx).unwrap();
    assert!(
        out.starts_with("Not allowed: delegation through the model gateway is reserved for the owner"),
        "{out}"
    );
}

#[test]
fn an_invoked_skills_attachment_allows() {
    let path = session(
        "attachment",
        &[
            r#"{"type":"attachment","attachment":{"type":"invoked_skills","skills":[{"name":"other","path":"/skills/other/SKILL.md","content":"..."},{"name":"delegate","path":"/skills/delegate/SKILL.md","content":"..."}]}}"#,
        ],
    );
    assert!(run(&mcp("mcp__model-gateway__run", &path), &quiet()).is_none());
}

#[test]
fn a_subagent_skill_call_counts() {
    let dir = scratch("subagent");
    let main = dir.join("session.jsonl");
    std::fs::write(&main, NOTHING.join("\n")).unwrap();
    let deep = dir.join("session").join("subagents").join("nested");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(
        deep.join("agent-explore_1.jsonl"),
        SKILL_LOADED.join("\n"),
    )
    .unwrap();
    // Another subagent's transcript is not this one's.
    std::fs::write(deep.join("agent-other.jsonl"), NOTHING.join("\n")).unwrap();
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "session",
        "tool_name": "mcp__model-gateway__run",
        "transcript_path": main.to_string_lossy(),
        "agent_id": "explore_1",
        "agent_type": "Explore",
        "tool_input": {},
    })
    .to_string();
    assert!(run(&payload, &quiet()).is_none());
}

#[test]
fn an_unreadable_subagent_transcript_proves_nothing() {
    let dir = scratch("subagent-unreadable");
    let main = dir.join("session.jsonl");
    std::fs::write(&main, NOTHING.join("\n")).unwrap();
    let subagents = dir.join("session").join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    // Found, but not UTF-8, so it cannot be read as a transcript.
    std::fs::write(subagents.join("agent-a1.jsonl"), [0xff, 0xfe]).unwrap();
    let payload = json!({
        "tool_name": "mcp__model-gateway__run",
        "transcript_path": main.to_string_lossy(),
        "agent_id": "a1",
        "tool_input": {},
    })
    .to_string();
    let out = reason(&payload, &quiet()).unwrap();
    assert!(
        out.starts_with("Not allowed: delegation through the model gateway is reserved for the owner"),
        "{out}"
    );
}

#[test]
fn an_unsafe_agent_id_is_ignored() {
    let dir = scratch("unsafe-id");
    let main = dir.join("session.jsonl");
    std::fs::write(&main, NOTHING.join("\n")).unwrap();
    let subagents = dir.join("session").join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    std::fs::write(
        subagents.join("agent-evil.jsonl"),
        SKILL_LOADED.join("\n"),
    )
    .unwrap();
    let ctx = quiet();
    for id in ["../evil", "", "agent/1", "a b"] {
        let payload = json!({
            "tool_name": "mcp__model-gateway__batch",
            "transcript_path": main.to_string_lossy(),
            "agent_id": id,
            "tool_input": {},
        })
        .to_string();
        let out = reason(&payload, &ctx).unwrap();
        assert!(
            out.starts_with("Not allowed: delegation through the model gateway is reserved for the owner"),
            "{id}: {out}"
        );
    }
}

#[test]
fn an_unreadable_transcript_denies_and_names_delegate() {
    let ctx = quiet();
    let missing = Path::new("/nonexistent/delegate-gate/session.jsonl");
    let out = reason(&mcp("mcp__model-gateway__run", missing), &ctx).unwrap();
    assert!(out.starts_with("Not allowed: the session transcript cannot be read"), "{out}");
    assert!(out.contains("delegate"), "{out}");
    // No transcript path at all.
    let payload = json!({"tool_name": "mcp__model_gateway__batch", "tool_input": {}}).to_string();
    let out = reason(&payload, &ctx).unwrap();
    assert!(out.starts_with("Not allowed: the session transcript cannot be read"), "{out}");
    // A directory is not a transcript.
    let dir = scratch("directory");
    let out = reason(&mcp("mcp__model-gateway__run", &dir), &ctx).unwrap();
    assert!(out.starts_with("Not allowed: the session transcript cannot be read"), "{out}");
    // An empty path has no file name, so no subagent directory either.
    let payload = json!({
        "tool_name": "mcp__model-gateway__run",
        "transcript_path": "",
        "agent_id": "abc",
        "tool_input": {},
    })
    .to_string();
    let out = reason(&payload, &ctx).unwrap();
    assert!(out.starts_with("Not allowed: the session transcript cannot be read"), "{out}");
}

#[test]
fn codex_skill_mention_allows() {
    let array = session(
        "codex-array",
        &[
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<skill>\n<name>delegate</name>\n<path>/skills/delegate/SKILL.md</path>\n</skill>"}]}}"#,
        ],
    );
    assert!(run(&mcp("mcp__model_gateway__batch", &array), &quiet()).is_none());
    let text = session(
        "codex-string",
        &[
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"<skill> <name>delegate</name> </skill>"}}"#,
        ],
    );
    assert!(run(&mcp("mcp__model-gateway__run", &text), &quiet()).is_none());
}

#[test]
fn a_codex_content_part_without_text_is_skipped() {
    let path = session(
        "codex-parts",
        // An image part carries no `text`, so it contributes no prose; the text
        // part after it does, and names the skill.
        &[
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_image","image_url":"file:///shot.png"},{"type":"input_text","text":"<skill>\n<name>delegate</name>\n</skill>"}]}}"#,
        ],
    );
    assert!(run(&mcp("mcp__model_gateway__run", &path), &quiet()).is_none());
}

#[test]
fn unparsable_payload_denies_only_gateway_text() {
    let ctx = quiet();
    let denied = [
        r#"{"tool_name": "Bash", "tool_input": {"command": "model-gateway run"#,
        r#"{"tool_name": "Bash", "tool_input": {"command": "env X=1 model-gateway batch"#,
        r#"{"tool_name": "mcp__model-gateway__run""#,
        r#"{"tool_name": "mcp__model_gateway__batch""#,
    ];
    for text in denied {
        let out = reason(text, &ctx).unwrap();
        assert!(out.contains("delegate"), "{text}: {out}");
    }
    let allowed = [
        "",
        "hello",
        r#"{"tool_name": "Bash", "tool_input": {"command": "model-gateway status"#,
        r#"{"tool_name": "mcp__model-gateway__ps""#,
        r#"{"command": "echo hi; model-gateway; run"}"#,
        r#"{"command": "mcp__model_gateway""#,
    ];
    for text in allowed {
        assert!(run(text, &ctx).is_none(), "{text}");
    }
}

#[test]
fn deep_recursion_stops_at_five() {
    let path = session("depth", &NOTHING);
    let ctx = quiet();
    assert!(reason(&shell_call("Bash", &nested(5), &path), &ctx).is_some());
    assert!(run(&shell_call("Bash", &nested(6), &path), &ctx).is_none());
}

#[test]
fn a_late_transcript_is_read_again() {
    let dir = scratch("late");
    let main = dir.join("session.jsonl");
    let written = main.clone();
    let ctx = Ctx {
        sleep: Box::new(move |_| {
            let _ = std::fs::write(&written, SKILL_LOADED.join("\n"));
        }),
    };
    let payload = json!({
        "tool_name": "mcp__model-gateway__run",
        "transcript_path": main.to_string_lossy(),
        "tool_input": {},
    })
    .to_string();
    assert!(run(&payload, &ctx).is_none());
}

#[test]
fn help_prints_usage_and_broken_stdin_allows() {
    let mut out = Vec::new();
    assert_eq!(run_cli(&["--help".to_string()], &mut std::io::empty(), &mut out), 0);
    assert!(String::from_utf8(out).unwrap().contains("usage: delegate-gate"));
    let mut out = Vec::new();
    assert_eq!(run_cli(&["-h".to_string()], &mut std::io::empty(), &mut out), 0);
    assert!(!out.is_empty());
    // A hook that cannot read its payload says nothing.
    let mut out = Vec::new();
    assert_eq!(run_cli(&[], &mut Broken, &mut out), 0);
    assert!(out.is_empty());
    // A deny is the one line, and the exit is still 0.
    let payload = r#"{"tool_name": "Bash", "tool_input": {"command": "model-gateway run""#;
    let mut out = Vec::new();
    assert_eq!(run_cli(&[], &mut payload.as_bytes(), &mut out), 0);
    assert!(String::from_utf8(out).unwrap().contains("permissionDecision"));
    // An allow prints nothing.
    let mut out = Vec::new();
    assert_eq!(run_cli(&[], &mut "not a payload".as_bytes(), &mut out), 0);
    assert!(out.is_empty());
}

#[test]
fn every_reason_says_not_allowed_and_never_explains_how_to_delegate() {
    // The owner starts delegation; a refusal must not teach an agent to load the skill or reach the gateway itself.
    for text in [crate::NO_EVIDENCE, crate::CANNOT_READ, crate::NOT_JSON] {
        assert!(text.starts_with("Not allowed:"), "{text}");
        assert!(text.contains("/delegate"), "{text}");
        for how in ["Skill tool", "load", "rating", "cheapest", "grill", "then retry"] {
            assert!(!text.contains(how), "{how} in {text}");
        }
    }
}
