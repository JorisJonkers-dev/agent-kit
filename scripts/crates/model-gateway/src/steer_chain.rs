//! The state of a steering chain, which outlives the gateway that supervises it (ADR-0021): one file per chain,
//! `steering/<chain>.json` in the state directory, rewritten whole, and the owner's stop beside it as
//! `steering/<chain>.cancel`. The limits are in the file, so a restarted supervisor reads them and cannot widen
//! them. Each run of a chain names its chain in `steering.chain` in its run directory.

use crate::error::GatewayError;
use crate::json::{self, Object, Value};
use crate::ports::Runtime;
use crate::state_file::state_dir;
use crate::steering::{self, Steering, MIN_FOLLOWUP_S};
use crate::text::join;

/// The file in a run directory that names the run's chain.
pub const POINTER_FILE: &str = "steering.chain";

#[derive(Clone, Debug, PartialEq)]
pub struct ChainState {
    pub id: String,
    pub started_ms: i64,
    pub max_followups: u32,
    pub max_seconds: f64,
    pub max_usd: f64,
    pub followups: u32,
    pub spent_usd: f64,
    /// The runs whose cost was not known, which were charged their cap.
    pub unknown_runs: u32,
    pub runs: Vec<String>,
    /// The run in progress: its id and its directory.
    pub current: Option<(String, String)>,
    /// The latest rule that matched and what was done about it.
    pub last: Option<(String, String)>,
    pub ended: Option<String>,
    /// What each rule could see of the chain's client, as the result reports it.
    pub rules: Value,
}

fn text(object: &Object, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_string)
}

fn number(object: &Object, key: &str) -> f64 {
    match object.get(key) {
        Some(Value::Num(number)) => *number,
        _ => 0.0,
    }
}

impl ChainState {
    fn to_json(&self) -> Value {
        let pair = |value: &Option<(String, String)>, a: &'static str, b: &'static str| value.as_ref().map_or(Value::Null, |(x, y)| json::object(vec![(a, Value::str(x)), (b, Value::str(y))]));
        json::object(vec![
            ("v", Value::Num(1.0)),
            ("id", Value::str(&self.id)),
            ("started_ms", Value::Num(self.started_ms as f64)),
            ("max_followups", Value::Num(f64::from(self.max_followups))),
            ("max_seconds", Value::Num(self.max_seconds)),
            ("max_usd", Value::Num(self.max_usd)),
            ("followups", Value::Num(f64::from(self.followups))),
            ("spent_usd", Value::Num(self.spent_usd)),
            ("unknown_runs", Value::Num(f64::from(self.unknown_runs))),
            ("runs", Value::Arr(self.runs.iter().map(|run| Value::str(run)).collect())),
            ("current", pair(&self.current, "run_id", "run_dir")),
            ("last", pair(&self.last, "rule", "action")),
            ("ended", self.ended.as_deref().map_or(Value::Null, Value::str)),
            ("rules", self.rules.clone()),
        ])
    }

    fn from_json(value: &Value) -> Option<ChainState> {
        let object = value.as_object()?;
        let pair = |key: &str, a: &str, b: &str| {
            let inner = object.get(key)?.as_object()?;
            Some((text(inner, a)?, text(inner, b)?))
        };
        let runs = match object.get("runs") {
            Some(Value::Arr(runs)) => runs.iter().filter_map(|run| run.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        };
        Some(ChainState {
            id: text(object, "id")?,
            started_ms: number(object, "started_ms") as i64,
            max_followups: number(object, "max_followups") as u32,
            max_seconds: number(object, "max_seconds"),
            max_usd: number(object, "max_usd"),
            followups: number(object, "followups") as u32,
            spent_usd: number(object, "spent_usd"),
            unknown_runs: number(object, "unknown_runs") as u32,
            runs,
            current: pair("current", "run_id", "run_dir"),
            last: pair("last", "rule", "action"),
            ended: text(object, "ended"),
            rules: object.get("rules").cloned().unwrap_or(Value::Null),
        })
    }

    /// The seconds the chain has left at `now_ms`.
    pub fn seconds_left(&self, now_ms: i64) -> f64 {
        self.max_seconds - (now_ms - self.started_ms) as f64 / 1000.0
    }

    pub fn usd_left(&self) -> f64 {
        self.max_usd - self.spent_usd
    }

    /// What stops another run of the chain from starting, or `None`: the follow-ups, then the time, then the dollars.
    pub fn limit_hit(&self, now_ms: i64) -> Option<String> {
        if self.followups >= self.max_followups {
            return Some(format!("limit: {} of {} follow-ups used", self.followups, self.max_followups));
        }
        if self.seconds_left(now_ms) < MIN_FOLLOWUP_S {
            return Some(format!("limit: {} s of the chain's {} s left", self.seconds_left(now_ms).max(0.0).floor(), self.max_seconds));
        }
        (self.usd_left() <= 0.0).then(|| format!("limit: ${} of ${} spent, unknown costs counted at their cap", self.spent_usd, self.max_usd))
    }

    /// What the chain says of itself, for the result and for `status`.
    pub fn report(&self, now_ms: i64) -> Value {
        let pair = |value: &Option<(String, String)>| value.as_ref().map_or(Value::Null, |(rule, action)| json::object(vec![("rule", Value::str(rule)), ("action", Value::str(action))]));
        json::object(vec![
            ("chain", Value::str(&self.id)),
            ("rules", self.rules.clone()),
            ("followups", Value::Num(f64::from(self.followups))),
            ("limits", json::object(vec![("max_followups", Value::Num(f64::from(self.max_followups))), ("max_seconds", Value::Num(self.max_seconds)), ("max_usd", Value::Num(self.max_usd))])),
            (
                "left",
                json::object(vec![
                    ("followups", Value::Num(f64::from(self.max_followups.saturating_sub(self.followups)))),
                    ("seconds", Value::Num(self.seconds_left(now_ms).max(0.0).floor())),
                    ("usd", Value::Num(self.usd_left().max(0.0))),
                ]),
            ),
            ("spent_usd", Value::Num(self.spent_usd)),
            ("unknown_cost_runs", Value::Num(f64::from(self.unknown_runs))),
            ("runs", Value::Arr(self.runs.iter().map(|run| Value::str(run)).collect())),
            ("last", pair(&self.last)),
            ("ended", self.ended.as_deref().map_or(Value::Null, Value::str)),
        ])
    }
}

/// What a finished run is charged against the chain's dollars: what it reported, or, when it reported nothing and
/// the client is not free, its own cap or the whole of the chain's.
pub fn charge(cost_usd: f64, free: bool, cap: Option<f64>, max_usd: f64) -> (f64, bool) {
    let unknown = !free && cost_usd <= 0.0;
    (if unknown { cap.unwrap_or(max_usd) } else { cost_usd }, unknown)
}

/// The chains of one machine.
pub struct Chains<'a> {
    pub runtime: &'a Runtime,
}

impl Chains<'_> {
    fn dir(&self) -> Result<String, GatewayError> {
        Ok(join(&[&state_dir(&self.runtime.env)?, "steering"]))
    }

    pub fn state_path(&self, id: &str) -> Result<String, GatewayError> {
        Ok(join(&[&self.dir()?, &format!("{id}.json")]))
    }

    pub fn cancel_path(&self, id: &str) -> Result<String, GatewayError> {
        Ok(join(&[&self.dir()?, &format!("{id}.cancel")]))
    }

    pub fn load(&self, id: &str) -> Result<ChainState, GatewayError> {
        let unknown = || GatewayError::new("unknown-chain", format!("no steering chain {id} is in the state directory"));
        let raw = self.runtime.files.read_text(&self.state_path(id)?).map_err(|_| unknown())?;
        json::parse(&raw).ok().and_then(|value| ChainState::from_json(&value)).ok_or_else(unknown)
    }

    pub fn save(&self, state: &ChainState) -> Result<(), GatewayError> {
        let path = self.state_path(&state.id)?;
        self.runtime.files.mkdir_all(&join(&[&self.dir()?])).map_err(GatewayError::from_fs)?;
        self.runtime.files.write_atomic(&path, &format!("{}\n", json::pretty(&state.to_json()))).map_err(GatewayError::from_fs)
    }

    /// Whether the owner stopped the chain.
    pub fn cancelled(&self, id: &str) -> bool {
        self.cancel_path(id).is_ok_and(|path| self.runtime.files.exists(&path) == Ok(true))
    }

    /// Stops the chain; `true` when this call is the one that did.
    pub fn cancel(&self, id: &str) -> bool {
        let made = self.cancel_path(id).and_then(|path| self.runtime.files.mkdir_all(&join(&[&self.dir()?])).map_err(GatewayError::from_fs).map(|()| path));
        made.is_ok_and(|path| self.runtime.files.create_exclusive(&path) == Ok(true))
    }

    /// The chain a run directory belongs to.
    pub fn of_run(&self, run_dir: &str) -> Option<String> {
        let id = self.runtime.files.read_text(&join(&[run_dir, POINTER_FILE])).ok()?;
        Some(id.trim().to_string()).filter(|id| steering::is_chain_id(id))
    }

    /// A new chain for a run that asked for steering, or the one it names, which a restarted supervisor joins as a
    /// follow-up: refused when the chain ended, was stopped, or has spent a limit.
    pub fn open(&self, steering: &Steering, rules: Value) -> Result<ChainState, GatewayError> {
        let now = self.runtime.clock.now_ms();
        let Some(id) = &steering.chain else {
            let id = format!("steer-{now}-{}", crate::commands::random_suffix());
            let state = ChainState {
                id,
                started_ms: now,
                max_followups: steering.max_followups,
                max_seconds: steering.max_seconds,
                max_usd: steering.max_usd,
                followups: 0,
                spent_usd: 0.0,
                unknown_runs: 0,
                runs: Vec::new(),
                current: None,
                last: None,
                ended: None,
                rules,
            };
            self.save(&state)?;
            return Ok(state);
        };
        let mut state = self.load(id)?;
        let refused = |why: String| GatewayError::new("steering-limit", format!("chain {id} cannot take another run: {why}"));
        if self.cancelled(id) {
            return Err(refused("the owner cancelled it".to_string()));
        }
        if let Some(ended) = &state.ended {
            return Err(refused(format!("it ended ({ended})")));
        }
        if let Some(limit) = state.limit_hit(now) {
            return Err(refused(limit));
        }
        state.followups += 1;
        self.save(&state)?;
        Ok(state)
    }

    /// A run of the chain began: it is the chain's current run.
    pub fn attach(&self, id: &str, run_id: &str, run_dir: &str) -> Result<(), GatewayError> {
        let mut state = self.load(id)?;
        state.current = Some((run_id.to_string(), run_dir.to_string()));
        self.save(&state)?;
        self.runtime.files.write_text(&join(&[run_dir, POINTER_FILE]), &format!("{id}\n")).map_err(GatewayError::from_fs)
    }

    /// A run of the chain ended: what it cost is added to what the chain spent.
    pub fn record(&self, id: &str, run_id: &str, amount: f64, unknown: bool) -> Result<(), GatewayError> {
        let mut state = self.load(id)?;
        if !state.runs.iter().any(|run| run == run_id) {
            state.runs.push(run_id.to_string());
            state.spent_usd += amount;
            state.unknown_runs += u32::from(unknown);
        }
        self.save(&state)
    }
}

/// The chain `status` shows for a run: its report, and whether the owner stopped it.
pub fn status_of(runtime: &Runtime, run_dir: &str) -> Option<Value> {
    let chains = Chains { runtime };
    let state = chains.load(&chains.of_run(run_dir)?).ok()?;
    let Value::Obj(mut report) = state.report(runtime.clock.now_ms()) else { return None };
    report.set("cancelled", Value::Bool(chains.cancelled(&state.id)));
    Some(Value::Obj(report))
}
