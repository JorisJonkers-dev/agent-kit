//! What the ledger says of the plans: the runs that drew on an account, and the cap an account has reached.

use super::machine::{now_ms, Machine};
use crate::quota::{self, Draw};
use crate::timestamps;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

const DEFAULTS: &str = r#"{"version": 1, "clients": {}, "models": [],
  "settings": {"availability_window_minutes": 60, "max_batch_delegations": 50, "max_parallel_per_client": 3,
    "metered_personal_caps": {"per_day_usd": 5, "per_workflow_usd": 2},
    "output_allowance_tokens": {"frontier": 16000, "hard": 6000, "routine": 2000, "trivial": 500},
    "plan_warning_ratio": 0.8, "summary_max_chars": 1500}
}"#;

fn machine() -> Machine {
    Machine::new(DEFAULTS)
}

fn ledger_run(at_ms: i64, extra: &str) -> String {
    format!(r#"{{"at":"{}","client":"opencode","cost_usd":0,"model":"m","outcome":"ok","run_id":"r","workflow":"w"{extra}}}"#, timestamps::to_iso(at_ms))
}

#[test]
fn the_draws_are_the_runs_of_the_ledger_that_recorded_one() {
    let machine = machine();
    machine.write_ledger(&[ledger_run(now_ms() - HOUR, r#","allowance_usd":2.5,"litellm_cost_usd":0.5,"litellm_model_id":"vibe-study/deepseek""#)]);
    assert_eq!(quota::draws(&machine.runtime, now_ms()), [Draw { at_ms: now_ms() - HOUR, allowance_usd: Some(2.5), cost_usd: Some(0.5), account: Some("vibe-study".into()) }]);
    // Reservations, settlements, runs without a draw or with a time that is none are not draws.
    machine.write_ledger(&[
        r#"{"kind":"settled","run_id":"r","workflow":"w","client":"c","cost_class":"free","cost_usd":1,"reserved_at":"2026-11-04T09:00:00.000Z","settled_at":"2026-11-04T09:01:00.000Z"}"#.to_string(),
        ledger_run(now_ms(), ""),
        r#"{"at":"soon","allowance_usd":1}"#.to_string(),
        r#"{"at":"2026-11-04T09:00:00.000Z","allowance_usd":1,"litellm_model_id":"nobody"}"#.to_string(),
    ]);
    assert_eq!(quota::draws(&machine.runtime, now_ms()).iter().map(|draw| draw.account.clone()).collect::<Vec<_>>(), [None]);
    assert_eq!(quota::draws(&Machine::new(DEFAULTS).runtime, now_ms()), []);
}

#[test]
fn only_the_last_32_days_of_a_large_ledger_are_read() {
    let machine = machine();
    // 4000 old runs (about 900 KB, over three chunks), then 1500 recent ones (over one chunk by themselves).
    let old = now_ms() - 100 * DAY;
    let mut lines: Vec<String> = (0..4000).map(|at| ledger_run(old + at, r#","allowance_usd":1,"litellm_model_id":"opencode-go/old""#)).collect();
    lines.push(r#"{"kind":"settled","run_id":"r","workflow":"w","client":"c","cost_class":"free","cost_usd":1,"reserved_at":"2026-08-04T09:00:00.000Z","settled_at":"2026-08-04T09:01:00.000Z"}"#.to_string());
    lines.extend((0..1500).map(|at| ledger_run(now_ms() - HOUR - at, r#","allowance_usd":0.01,"litellm_model_id":"opencode-go/new""#)));
    machine.write_ledger(&lines);
    let drawn = quota::draws(&machine.runtime, now_ms());
    assert_eq!(drawn.len(), 1500);
    assert!(drawn.iter().all(|draw| draw.at_ms >= now_ms() - 32 * DAY && draw.allowance_usd == Some(0.01)));
    // A ledger that is all recent is read whole, one that is not there or cannot be read gives nothing.
    machine.write_ledger(&lines[4001..4010]);
    assert_eq!(quota::draws(&machine.runtime, now_ms()).len(), 9);
    std::fs::remove_file(machine.ledger_file()).expect("remove");
    assert_eq!(quota::draws(&machine.runtime, now_ms()), []);
    std::fs::create_dir_all(machine.ledger_file()).expect("a directory where the ledger would be");
    assert_eq!(quota::draws(&machine.runtime, now_ms()), []);
}

#[test]
fn an_account_cap_is_reached_when_the_month_or_the_cycle_has_spent_it() {
    let now = now_ms();
    let draw = |cost: Option<f64>, allowance: Option<f64>, account: &str| Draw { at_ms: now - 1, allowance_usd: allowance, cost_usd: cost, account: Some(account.to_string()) };
    let monthly = (12.7, "units-per-month".to_string());
    assert!(quota::cap_reached(&[draw(Some(12.7), None, "vibe-api")], "vibe-api", &monthly, now));
    assert!(!quota::cap_reached(&[draw(Some(12.6), None, "vibe-api"), draw(Some(50.0), None, "vibe")], "vibe-api", &monthly, now));
    let cycle = (40.0, "units-per-30-days".to_string());
    assert!(quota::cap_reached(&[draw(None, Some(40.0), "opencode-go")], "opencode-go", &cycle, now));
    assert!(!quota::cap_reached(&[draw(None, Some(39.0), "opencode-go")], "opencode-go", &cycle, now));
}
