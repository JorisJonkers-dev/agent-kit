// SPDX-License-Identifier: GPL-3.0-only
//! Tests for a workflow's spend cap: the sum the ledger gives, the refusal that stops the next run, retry, climb
//! or repair round, and the figures `workflow list` and `usage` show against the cap.

use super::machine::{Machine, DEFAULTS};
use crate::budget::{self, Spend, EXCEEDED};
use crate::commands::{run as command, Command};
use crate::config::CostClass;
use crate::json::{compact, parse, Object, Value};
use crate::ledger::{LedgerEntry, LedgerRecord, ReservationRecord};
use crate::state_file::workflows_path;
use crate::workflows;

fn machine() -> Machine {
    Machine::new(DEFAULTS)
}

/// A ledger line of one run of `workflow`, at what it cost.
fn ran(workflow: &str, cost_usd: f64) -> LedgerEntry {
    LedgerEntry::Run(LedgerRecord {
        at: "2026-11-04T09:30:00.000Z".to_string(),
        client: "claude".to_string(),
        cost_class: Some(CostClass::MeteredPersonal),
        cost_usd,
        model: "claude-sonnet-5-5".to_string(),
        ok: true,
        reason: None,
        unavailable_until: None,
        run_id: format!("{workflow}-{cost_usd}"),
        tokens: None,
        workflow: workflow.to_string(),
        batch_id: None,
        delegation: None,
        allowance_usd: None,
        litellm_cost_usd: None,
        litellm_model_id: None,
        detail: None,
    })
}

/// A reservation the caps hold: it has spent nothing yet.
fn held(workflow: &str, estimate_usd: f64) -> LedgerEntry {
    LedgerEntry::Reservation(ReservationRecord {
        run_id: format!("held-{workflow}"),
        workflow: workflow.to_string(),
        client: "hermes".to_string(),
        cost_class: CostClass::MeteredPersonal,
        model: "hermes-hard".to_string(),
        estimate_usd,
        reserved_at: "2026-11-04T09:00:00.000Z".to_string(),
        expires_at: "2026-11-04T11:00:00.000Z".to_string(),
        run_dir: "/run".to_string(),
    })
}

fn object(text: &str) -> Object {
    match parse(text).expect("JSON") {
        Value::Obj(object) => object,
        other => panic!("{other:?}"),
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.as_object().and_then(|object| object.get(key)).unwrap_or_else(|| panic!("{key} is a member of {value:?}"))
}

fn line(workflow: &str, cost_usd: f64) -> String {
    format!(
        r#"{{"at":"2026-11-04T09:30:00.000Z","client":"claude","cost_class":"metered-personal","cost_usd":{cost_usd},"model":"claude-sonnet-5-5","outcome":"ok","run_id":"other","workflow":"{workflow}"}}"#
    )
}

#[test]
fn the_sum_is_every_line_of_the_workflow_and_nothing_else() {
    let entries = vec![ran("w", 0.5), ran("w", 1.5), ran("w", 0.35), ran("other", 9.0), held("w", 4.0)];
    // Rounds, attempts and a pricier model leave their own lines, and a reservation has spent nothing yet.
    assert_eq!(budget::spent(&entries, "w"), 2.35);
    assert_eq!(budget::spent(&entries, "other"), 9.0);
    assert_eq!(budget::spent(&entries, "unheard-of"), 0.0);
    assert_eq!(budget::spent(&[], "w"), 0.0);
}

#[test]
fn a_cap_the_ledger_has_reached_refuses_and_names_what_was_spent() {
    let entries = vec![ran("w", 2.0)];
    let spend = Spend::of(&entries, "w", 2.0);
    assert_eq!(spend, Spend { cap_usd: 2.0, spent_usd: 2.0 });
    assert!(spend.reached());
    assert_eq!(
        spend.message("w"),
        "workflow w has spent $2.00 of its $2.00 budget: no run, retry, climb or repair round of it starts once the cap is reached"
    );
    let error = budget::require_room(&entries, "w", 2.0).expect_err("the cap is reached");
    assert_eq!((error.code.as_str(), error.message.as_str()), (EXCEEDED, spend.message("w").as_str()));
    // Under the cap there is room, and a workflow whose lines are all under it is not stopped.
    assert!(budget::require_room(&entries, "w", 2.5).is_ok());
    assert!(!Spend::of(&entries, "w", 2.5).reached());
    assert!(budget::require_room(&entries, "w", 1.0).is_err());
}

#[test]
fn a_cap_is_a_number_above_zero_or_nothing_at_all() {
    assert_eq!(budget::read_cap(None, "budget_usd").expect("no cap"), None);
    assert_eq!(budget::read_cap(Some(&Value::Num(5.5)), "budget_usd").expect("a cap"), Some(5.5));
    for bad in [r#"null"#, r#"0"#, r#"-2"#, r#""5""#, r#"true"#] {
        let error = budget::read_cap(Some(&parse(bad).expect("JSON")), "budget_usd").expect_err("refused");
        assert_eq!(
            (error.code.as_str(), error.message.as_str()),
            ("invalid-input", "budget_usd must be a number above 0"),
            "{bad}"
        );
    }
}

#[test]
fn a_workflow_record_reads_the_spend_cap_it_was_written_with() {
    let written = r#"{"version":1,"workflows":[{"budget_usd":2.5,"name":"w","started_at":"2026-11-04T09:00:00.000Z"},{"name":"plain","started_at":"2026-11-04T09:00:00.000Z"}]}"#;
    let records = workflows::parse_file(written).expect("the workflows");
    assert_eq!(records[0].budget_usd, Some(2.5));
    assert_eq!(records[1].budget_usd, None);
    for bad in [r#"{"version":1,"workflows":[{"budget_usd":"2","name":"w","started_at":"2026-11-04T09:00:00.000Z"}]}"#, r#"{"version":1,"workflows":[{"budget_usd":-1,"name":"w","started_at":"2026-11-04T09:00:00.000Z"}]}"#] {
        assert_eq!(
            workflows::parse_file(bad).expect_err("refused"),
            "workflows[0].budget_usd must be a number above 0",
            "{bad}"
        );
    }
}

#[test]
fn a_workflow_takes_one_cap_and_a_later_caller_may_not_move_it() {
    let now = 1_793_786_400_000;
    let started = workflows::start(&[], "w", now, Some(2.0)).expect("started");
    assert_eq!(started.workflow.budget_usd, Some(2.0));
    let again = workflows::start(&started.workflows, "w", now, Some(2.0)).expect("the same cap");
    assert_eq!(again.workflow.budget_usd, Some(2.0));
    let error = workflows::start(&started.workflows, "w", now, Some(9.0)).err().expect("refused");
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("invalid-input", "workflow w runs under a budget of $2.00, so $9.00 may not be named: name the same budget or none")
    );
    // A run on a workflow without a cap puts none on it, and one that names none joins as it is.
    let plain = workflows::start(&[], "plain", now, None).expect("started");
    assert_eq!(plain.workflow.budget_usd, None);
    assert_eq!(workflows::require_budget(plain.workflows.first(), None, "plain").expect("no cap"), None);
    // A workflow that holds no cap takes the one a later caller names, so every run after it is held to it.
    let named = workflows::start(&plain.workflows, "plain", now, Some(1.5)).expect("the cap it takes");
    assert_eq!(named.workflow.budget_usd, Some(1.5));
    assert_eq!(named.workflows.first().and_then(|record| record.budget_usd), Some(1.5));
}

#[test]
fn workflow_start_takes_the_budget_and_the_commands_show_what_the_ledger_spent() {
    let machine = machine();
    let started = command(Command::WorkflowStart, "", &object(r#"{"budget_usd":2,"name":"w"}"#), &machine.runtime).expect("started");
    assert_eq!(
        compact(&started),
        r#"{"status":"ok","workflow":{"budget_usd":2,"ended_at":null,"name":"w","spent_usd":0,"started_at":"2026-11-04T10:00:00.000Z","state":"running"}}"#
    );
    let written = std::fs::read_to_string(workflows_path(&machine.runtime.env).expect("the workflows path")).expect("the workflows file");
    assert!(written.contains("\"budget_usd\": 2"), "{written}");

    machine.write_ledger(&[line("w", 0.5), line("other", 4.0)]);
    let listed = command(Command::WorkflowList, "", &Object::new(), &machine.runtime).expect("listed");
    assert_eq!(
        compact(&listed),
        r#"{"status":"ok","workflows":[{"budget_usd":2,"ended_at":null,"name":"w","spent_usd":0.5,"started_at":"2026-11-04T10:00:00.000Z","state":"running"}]}"#
    );

    // Ending it keeps the cap, and the figures with it.
    let ended = command(Command::WorkflowEnd, "", &object(r#"{"name":"w"}"#), &machine.runtime).expect("ended");
    assert_eq!(
        compact(&ended),
        r#"{"status":"ok","workflow":{"budget_usd":2,"ended_at":"2026-11-04T10:00:00.000Z","name":"w","spent_usd":0.5,"started_at":"2026-11-04T10:00:00.000Z","state":"ended"}}"#
    );

    // A workflow without a cap is listed as it always was: no figures are read for it.
    let plain = command(Command::WorkflowStart, "", &object(r#"{"name":"plain"}"#), &machine.runtime).expect("started");
    assert_eq!(
        compact(&plain),
        r#"{"status":"ok","workflow":{"ended_at":null,"name":"plain","started_at":"2026-11-04T10:00:00.000Z","state":"running"}}"#
    );
}

#[test]
fn usage_lists_each_workflow_under_a_cap_with_what_it_spent_of_it() {
    let machine = machine();
    command(Command::WorkflowStart, "", &object(r#"{"budget_usd":2,"name":"w"}"#), &machine.runtime).expect("started");
    command(Command::WorkflowStart, "", &object(r#"{"budget_usd":5,"name":"other"}"#), &machine.runtime).expect("started");
    command(Command::WorkflowStart, "", &object(r#"{"name":"plain"}"#), &machine.runtime).expect("started");
    machine.write_ledger(&[line("w", 0.5), line("w", 1.75), line("other", 4.0), line("plain", 9.0)]);

    let report = command(Command::Usage, "", &object(r#"{"workflow":"w"}"#), &machine.runtime).expect("the report");
    // One workflow, the one the caller named: its cap, and what the ledger says it spent of it.
    assert_eq!(compact(field(&report, "budgets")), r#"[{"budget_usd":2,"spent_usd":2.25,"workflow":"w"}]"#);

    let every = command(Command::Usage, "", &Object::new(), &machine.runtime).expect("the report");
    assert_eq!(
        compact(field(&every, "budgets")),
        r#"[{"budget_usd":5,"spent_usd":4,"workflow":"other"},{"budget_usd":2,"spent_usd":2.25,"workflow":"w"}]"#
    );
}
