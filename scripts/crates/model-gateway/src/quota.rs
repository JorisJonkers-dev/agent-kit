//! What the ledger says of the plans a chain draws on: the runs that drew on an account, and whether an account has spent
//! its declared cap, which is what lets a chain step with no price estimate run (its account's cap bounds it) and passes
//! the step over once the ledger shows the cap reached.

use crate::ports::Runtime;
use crate::timestamps;

/// Go's accounts: the 30-day cycle starts at this moment and every 30 days after it.
const GO_CYCLE_ANCHOR: &str = "2026-11-04T10:41:00.000Z";
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const GO_CYCLE_MS: i64 = 30 * DAY_MS;

/// What the ledger says of one finished run's draw on the plans.
#[derive(Clone, Debug, PartialEq)]
pub struct Draw {
    pub at_ms: i64,
    pub allowance_usd: Option<f64>,
    pub cost_usd: Option<f64>,
    /// The account of the deployment that served the run: the part of its id before the slash.
    pub account: Option<String>,
}

/// The longest window read: Go's 30-day cycle and a calendar month of up to 31 days, with a day of margin.
const HORIZON_MS: i64 = 32 * DAY_MS;

/// How much of the ledger is read at a time, from its end.
const CHUNK: u64 = 256 * 1024;

/// The run a ledger line holds; a reservation, a settlement and a line that is none are not runs.
fn run_of(line: &str) -> Option<crate::ledger::LedgerRecord> {
    if let Some(crate::ledger::LedgerEntry::Run(run)) = crate::ledger_file::parse_ledger_line(line) { Some(run) } else { None }
}

/// The ledger's lines newer than `cutoff_ms`, read from the end of the file in chunks until a run older than the
/// cutoff is reached, so a ledger of years is never held whole. Lines of the oldest chunk may be older than the
/// cutoff, and the caller filters them. A ledger that cannot be read gives none.
fn recent_lines(path: &str, cutoff_ms: i64) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else { return Vec::new() };
    let mut position = file.metadata().map_or(0, |meta| meta.len());
    let mut bytes: Vec<u8> = Vec::new();
    while position > 0 {
        let start = position.saturating_sub(CHUNK);
        let mut chunk = vec![0u8; (position - start) as usize];
        if file.seek(SeekFrom::Start(start)).and_then(|_| file.read_exact(&mut chunk)).is_err() {
            return Vec::new();
        }
        chunk.extend_from_slice(&bytes);
        bytes = chunk;
        position = start;
        // The first line is whole only when the start of the file is in hand; otherwise the next one is.
        let text = String::from_utf8_lossy(&bytes);
        let oldest = text.lines().nth(usize::from(position > 0));
        let older = oldest.and_then(run_of).is_some_and(|run| timestamps::parse(&run.at).is_some_and(|at| at < cutoff_ms));
        if older {
            break;
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    text.lines().skip(usize::from(position > 0)).map(str::to_string).collect()
}

/// Every recent run of the ledger that drew on a plan, with when. Only the last 32 days are read.
pub fn draws(runtime: &Runtime, now_ms: i64) -> Vec<Draw> {
    let Ok(path) = crate::locations::ledger_path(&runtime.env) else { return Vec::new() };
    let cutoff = now_ms - HORIZON_MS;
    recent_lines(&path, cutoff)
        .iter()
        .filter_map(|line| run_of(line))
        .filter(|run| run.allowance_usd.is_some() || run.litellm_cost_usd.is_some())
        .filter_map(|run| {
            Some(Draw {
                at_ms: timestamps::parse(&run.at).filter(|at| *at >= cutoff)?,
                allowance_usd: run.allowance_usd,
                cost_usd: run.litellm_cost_usd,
                account: run.litellm_model_id.as_deref().and_then(|id| id.split_once('/')).map(|(account, _)| account.to_string()),
            })
        })
        .collect()
}

/// Whether `account` has spent its declared `cap` (`routing.json accounts`, `(limit, unit)`) at `now_ms`: a monthly
/// account counts LiteLLM's price of each request its deployments served since the first of the month, a 30-day
/// account the allowance its requests drew since the cycle began. This is what lets a chain step with no price
/// estimate run: its account's cap bounds it, and the step is passed over once the ledger shows the cap reached.
pub fn cap_reached(draws: &[Draw], account: &str, cap: &(f64, String), now_ms: i64) -> bool {
    let spent: f64 = if cap.1 == "units-per-month" {
        let month = month_start(now_ms);
        draws.iter().filter(|draw| draw.at_ms >= month && draw.account.as_deref() == Some(account)).filter_map(|draw| draw.cost_usd).sum()
    } else {
        let cycle = go_cycle_start(now_ms);
        draws.iter().filter(|draw| draw.at_ms >= cycle).filter_map(|draw| draw.allowance_usd).sum()
    };
    spent >= cap.0
}

/// The start of the 30-day cycle Go's cap runs in at `now_ms`.
fn go_cycle_start(now_ms: i64) -> i64 {
    let anchor = timestamps::parse(GO_CYCLE_ANCHOR).expect("the anchor is a timestamp");
    anchor + (now_ms - anchor).div_euclid(GO_CYCLE_MS) * GO_CYCLE_MS
}

/// The first of the month `now_ms` falls in, at 00:00 UTC.
fn month_start(now_ms: i64) -> i64 {
    let day = timestamps::to_iso(now_ms);
    timestamps::parse(&format!("{}-01T00:00:00.000Z", &day[..7])).expect("the first of a month is a timestamp")
}
