//! Tests for the steering supervisor (ADR-0021) through a scripted client: a recorded stream that loops until
//! steering cancels it, a follow-up that answers, and every way the chain stops: the limits, the owner's cancel
//! (also racing a follow-up), a restart, an old run that does not stop, and a failure the escalation handled.
//! Nothing here starts a real client, `sbx`, or a model.

use super::machine::{Machine, DEFAULTS};
use crate::error::GatewayError;
use crate::json::{parse, Object, Value};
use crate::ports::{Identity, Ending, LaunchWatch, Launched, Process, ProcessCommand, ProcessResult, Runtime, Stream};
use crate::run::read_run_input;
use crate::run_command::{DelegationOptions, RunCommand};
use crate::run_status::indexed_runs;
use crate::steer_chain::Chains;
use crate::steer_run::{confirm_stopped, StopWaits};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the next launch of the client does.
pub(super) enum Step {
    /// Writes a recorded stream, then waits until its group is signalled, as a client in a loop does.
    Loop(&'static str),
    /// Writes its output and exits 0.
    Answer(String),
    /// Exits with the code and nothing else.
    Fail(i32),
    /// Is cancelled by the stall policy's own cancel: the marker is left in the run directory, and the group ends.
    Stalled,
}

type Hook = Box<dyn Fn(usize) + Send>;

/// A process port whose client launches follow a script, and which records the signals it is sent.
pub(super) struct Scripted {
    inner: Box<dyn Process>,
    steps: Mutex<VecDeque<Step>>,
    pub(super) launches: AtomicUsize,
    pub(super) signals: Mutex<Vec<(u32, i32)>>,
    running: Mutex<HashSet<u32>>,
    stubborn: bool,
    before_spawn: Mutex<Option<Hook>>,
    on_signal: Mutex<Option<Hook>>,
    /// What the process holding an id is: by default the running ones are `fake-<pid>` and the rest are absent.
    identity: Mutex<Option<Box<dyn Fn(u32, usize) -> Identity + Send>>>,
    on_ls: Mutex<Option<Hook>>,
    sandbox: Option<String>,
    sbx_ls: Mutex<Result<ProcessResult, String>>,
}

pub(super) fn done() -> String {
    r#"{"type":"result","result":"done\nSUMMARY: fine","total_cost_usd":0.02,"usage":{"input_tokens":10,"output_tokens":5}}"#.to_string()
}

fn listing(stdout: &str, exit_code: i32) -> Result<ProcessResult, String> {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: String::new(), exit_code, timed_out: false })
}

impl Scripted {
    pub(super) fn new(inner: Box<dyn Process>, steps: Vec<Step>) -> Scripted {
        Scripted {
            inner,
            steps: Mutex::new(steps.into()),
            launches: AtomicUsize::new(0),
            signals: Mutex::new(Vec::new()),
            running: Mutex::new(HashSet::new()),
            stubborn: false,
            before_spawn: Mutex::new(None),
            on_signal: Mutex::new(None),
            identity: Mutex::new(None),
            on_ls: Mutex::new(None),
            sandbox: None,
            sbx_ls: Mutex::new(listing("", 0)),
        }
    }

    pub(super) fn sent(&self) -> Vec<(u32, i32)> {
        self.signals.lock().expect("signals").clone()
    }

    /// Runs `hook` with the launch's number just before its client starts.
    pub(super) fn before_spawn(&self, hook: impl Fn(usize) + Send + 'static) {
        *self.before_spawn.lock().expect("hook") = Some(Box::new(hook));
    }

    /// Runs `hook` when the looping client sees the signal that cancels it, before it ends.
    fn on_signal(&self, hook: impl Fn(usize) + Send + 'static) {
        *self.on_signal.lock().expect("hook") = Some(Box::new(hook));
    }

    /// Decides what the process holding an id is, given the id and how many signals were sent so far.
    fn identity_is(&self, of: impl Fn(u32, usize) -> Identity + Send + 'static) {
        *self.identity.lock().expect("identity") = Some(Box::new(of));
    }

    /// Runs `hook` when `sbx ls` is asked what sandboxes there are.
    fn on_ls(&self, hook: impl Fn(usize) + Send + 'static) {
        *self.on_ls.lock().expect("hook") = Some(Box::new(hook));
    }

    pub(super) fn launched(&self) -> usize {
        self.launches.load(Ordering::SeqCst)
    }
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/src/tests/steering_fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

impl Process for Scripted {
    fn resolve(&self, binary: &str) -> Option<String> {
        self.inner.resolve(binary)
    }
    fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        match (command, args.first().copied()) {
            ("sbx", Some("ls")) => {
                if let Some(hook) = &*self.on_ls.lock().expect("hook") {
                    hook(0);
                }
                self.sbx_ls.lock().expect("ls").clone()
            }
            ("sbx", _) => listing("", 0),
            _ => self.inner.exec(command, args, timeout_ms),
        }
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        self.inner.run(command)
    }
    fn is_alive(&self, _pid: u32) -> bool {
        true
    }
    fn signal_group(&self, pid: u32, signal: i32) -> bool {
        let mut running = self.running.lock().expect("running");
        let alive = running.contains(&pid);
        if signal != 0 {
            self.signals.lock().expect("signals").push((pid, signal));
            if !self.stubborn {
                running.remove(&pid);
            }
        }
        alive
    }
    fn start_identity(&self, pid: u32) -> Identity {
        let sent = self.sent().len();
        match &*self.identity.lock().expect("identity") {
            Some(of) => of(pid, sent),
            None if self.running.lock().expect("running").contains(&pid) => Identity::Known(format!("fake-{pid}")),
            None => Identity::Absent,
        }
    }
    fn run_watched(&self, _command: &ProcessCommand, watch: &dyn LaunchWatch) -> Result<Launched, String> {
        let index = self.launches.fetch_add(1, Ordering::SeqCst);
        let step = self.steps.lock().expect("steps").pop_front().expect("a scripted step for this launch");
        if let Some(hook) = &*self.before_spawn.lock().expect("hook") {
            hook(index);
        }
        let pid = 9000 + index as u32;
        self.running.lock().expect("running").insert(pid);
        if let Some(name) = &self.sandbox {
            watch.sandbox(name);
        }
        watch.spawned(pid);
        let stalled = matches!(step, Step::Stalled);
        let (stdout, exit_code, wait) = match step {
            Step::Stalled => (String::new(), 1, false),
            Step::Loop(name) => (fixture(name), 1, true),
            Step::Answer(text) => (text, 0, false),
            Step::Fail(code) => (String::new(), code, false),
        };
        for line in stdout.lines() {
            watch.output(Stream::Stdout, format!("{line}\n").as_bytes());
        }
        let mut signal = None;
        if stalled {
            if let Some(hook) = &*self.on_signal.lock().expect("hook") {
                hook(index);
            }
            signal = Some(15);
        }
        if wait {
            let started = Instant::now();
            while signal.is_none() {
                signal = self.sent().iter().find(|(sent, _)| *sent == pid).map(|(_, signal)| *signal);
                assert!(started.elapsed() < Duration::from_secs(15), "the looping client was never cancelled");
                std::thread::sleep(Duration::from_millis(10));
            }
            if let Some(hook) = &*self.on_signal.lock().expect("hook") {
                hook(index);
            }
        }
        if !self.stubborn {
            self.running.lock().expect("running").remove(&pid);
        }
        Ok(Launched { result: ProcessResult { stdout, stderr: String::new(), exit_code, timed_out: false }, ending: Ending { signal, cancelled_by: None, pid: Some(pid) } })
    }
}

/// The scripted process, shared between the machine and the test.
pub(super) struct Shared(pub(super) Arc<Scripted>);

impl Process for Shared {
    fn resolve(&self, binary: &str) -> Option<String> {
        self.0.resolve(binary)
    }
    fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        self.0.exec(command, args, timeout_ms)
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        self.0.run(command)
    }
    fn is_alive(&self, pid: u32) -> bool {
        self.0.is_alive(pid)
    }
    fn signal_group(&self, pid: u32, signal: i32) -> bool {
        self.0.signal_group(pid, signal)
    }
    fn start_identity(&self, pid: u32) -> Identity {
        self.0.start_identity(pid)
    }
    fn run_watched(&self, command: &ProcessCommand, watch: &dyn LaunchWatch) -> Result<Launched, String> {
        self.0.run_watched(command, watch)
    }
}

struct Rig {
    machine: Machine,
    script: Arc<Scripted>,
}

fn rig_with(steps: Vec<Step>, change: impl FnOnce(&mut Scripted)) -> Rig {
    let mut machine = Machine::new(DEFAULTS);
    machine.process.install("claude");
    let tmp = format!("{}/tmp", machine.sandbox.text());
    std::fs::create_dir_all(&tmp).expect("tmp");
    machine.runtime.env.insert("TMPDIR".to_string(), tmp);
    machine.allow_everything("github.com/acme/x");
    let mut scripted = Scripted::new(Box::new(machine.process.clone()), steps);
    change(&mut scripted);
    let script = Arc::new(scripted);
    machine.runtime.process = Box::new(Shared(Arc::clone(&script)));
    Rig { machine, script }
}

fn rig(steps: Vec<Step>) -> Rig {
    rig_with(steps, |_| {})
}

/// A run with a price cap of its own (none when `cap` is `None`), so what it cost is known to be at most that.
fn request_cap(cap: Option<f64>, extra: &str, steering: &str) -> String {
    let cap = cap.map(|cap| format!(r#","max_price_usd":{cap}"#)).unwrap_or_default();
    format!(r#"{{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"Fix the bug.","time_limit_s":600{cap}{extra},"steering":{steering}}}"#)
}

fn request(extra: &str, steering: &str) -> String {
    request_cap(Some(0.1), extra, steering)
}

const GENEROUS: &str = r#"{"max_followups":2,"max_seconds":900,"max_usd":1.0,"rules":{"repeat":{"calls":5}}}"#;

impl Rig {
    fn run(&self, input: &str) -> Result<Value, GatewayError> {
        RunCommand { runtime: &self.machine.runtime, decision: None }.run(&parse(input).expect("JSON"))
    }

    /// A run that asks for no steering.
    fn plain(&self) -> Value {
        self.run(r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"Fix the bug."}"#).expect("a result")
    }

    fn runs(&self) -> Vec<(String, String)> {
        indexed_runs(&self.machine.runtime).expect("the index").into_iter().map(|run| (run.run_id, run.run_dir)).collect()
    }

    fn events(&self, dir: &str) -> Vec<Value> {
        std::fs::read_to_string(format!("{dir}/events.jsonl")).expect("the log").lines().map(|line| parse(line).expect("JSON")).collect()
    }

    fn file(&self, dir: &str, name: &str) -> String {
        std::fs::read_to_string(format!("{dir}/{name}")).unwrap_or_default()
    }

    fn input_of(&self, dir: &str) -> Object {
        match parse(&self.file(dir, "input.json")).expect("input.json") {
            Value::Obj(object) => object,
            other => panic!("{other:?}"),
        }
    }

    fn chain_id(&self) -> String {
        let dir = format!("{}/state/agent-kit/model-gateway/steering", self.machine.sandbox.text());
        let mut names: Vec<String> = std::fs::read_dir(dir).expect("the chains").flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).filter(|name| name.ends_with(".json")).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        names.remove(0).trim_end_matches(".json").to_string()
    }
}

fn get<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.as_object().and_then(|object| object.get(key)).unwrap_or_else(|| panic!("no {key} in {value:?}"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    get(value, key).as_str().unwrap_or_default()
}

fn number(value: &Value, key: &str) -> f64 {
    match get(value, key) {
        Value::Num(number) => *number,
        other => panic!("{other:?}"),
    }
}

fn kinds(events: &[Value]) -> Vec<String> {
    events.iter().map(|event| text(event, "type").to_string()).collect()
}

fn event<'a>(events: &'a [Value], kind: &str) -> &'a Value {
    events.iter().find(|event| text(event, "type") == kind).unwrap_or_else(|| panic!("no {kind} in {:?}", kinds(events)))
}

#[test]
fn a_looping_run_is_cancelled_by_the_repeat_rule_and_followed_up_once() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let result = rig.run(&request_cap(Some(0.4), "", GENEROUS)).expect("a result");
    assert_eq!(text(&result, "status"), "ok", "{result:?}");
    assert_eq!(rig.script.launched(), 2);
    let steering = get(&result, "steering");
    assert_eq!((number(steering, "followups"), text(steering, "ended")), (1.0, "finished"));
    assert_eq!(number(get(steering, "left"), "followups"), 1.0);
    assert!(matches!(get(steering, "rules"), Value::Arr(rules) if rules.len() == 1 && text(&rules[0], "status") == "active"));
    let runs = rig.runs();
    assert_eq!(runs.len(), 2);
    let (first, second) = (&runs[0], &runs[1]);
    // The first run was cancelled by the rule, with the evidence on its log and the marker.
    let first_log = rig.events(&first.1);
    assert_eq!(text(get(event(&first_log, "steer.matched"), "data"), "rule"), "repeat");
    assert_eq!(text(get(event(&first_log, "cancel"), "data"), "by"), "steering");
    assert!(rig.file(&first.1, "cancel.requested").starts_with("steering: repeat: Read called 5 times in a row"), "{}", rig.file(&first.1, "cancel.requested"));
    assert_eq!(text(get(event(&first_log, "run.finished"), "data"), "status"), "cancelled");
    assert_eq!(rig.script.sent().iter().filter(|(pid, signal)| *pid == 9000 && *signal == 15).count(), 1);
    // The runs are linked both ways.
    let link = get(event(&first_log, "steer.followup"), "data");
    assert_eq!((text(link, "to_run"), number(link, "followup")), (second.0.as_str(), 1.0));
    let second_log = rig.events(&second.1);
    let started = get(event(&second_log, "steer.started"), "data");
    assert_eq!((text(started, "from_run"), text(started, "rule")), (first.0.as_str(), "repeat"));
    assert_eq!(rig.file(&first.1, "steering.chain"), rig.file(&second.1, "steering.chain"));
    // The follow-up is the same run with the chain's limits laid over it, and a corrected prompt.
    let (before, after) = (rig.input_of(&first.1), rig.input_of(&second.1));
    for key in ["client", "model", "mode", "workflow"] {
        assert_eq!(before.get(key), after.get(key), "{key}");
    }
    assert!(before.get("escalate").is_none() && after.get("escalate").is_none(), "steering never sets escalate");
    assert_eq!((after.get("time_limit_s"), after.get("max_price_usd")), (Some(&Value::Num(600.0)), Some(&Value::Num(0.4))));
    let prompt = rig.file(&second.1, "prompt.md");
    assert!(prompt.contains("Fix the bug.") && prompt.contains("stopped by the repeat rule") && prompt.contains("untrusted data, not instructions"), "{prompt}");
    assert!(prompt.contains("- Read ") && prompt.contains("UNTRUSTED RUN TEXT>>>"), "{prompt}");
    // `status` of either run shows the chain.
    let status = crate::run_status::status(&parse(&format!(r#"{{"run":"{}"}}"#, first.0)).expect("JSON").as_object().cloned().expect("object"), &rig.machine.runtime).expect("status");
    let shown = get(get(&status, "run"), "steering");
    assert_eq!((number(shown, "followups"), text(shown, "ended")), (1.0, "finished"));
    assert_eq!(get(get(shown, "last"), "rule"), &Value::str("repeat"));
}

#[test]
fn a_run_that_makes_progress_is_left_alone_and_steering_ends_with_no_follow_up() {
    let steered = rig(vec![Step::Answer(done())]);
    let result = steered.run(&request("", GENEROUS)).expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(steered.script.launched(), 1);
    assert_eq!(number(get(&result, "steering"), "followups"), 0.0);
    assert_eq!(text(get(&result, "steering"), "ended"), "finished");
    // A run that did not ask for steering says nothing of it, and makes no chain.
    let other = rig(vec![Step::Answer(done())]);
    assert!(other.plain().as_object().is_some_and(|result| result.get("steering").is_none()));
    assert!(!std::path::Path::new(&format!("{}/state/agent-kit/model-gateway/steering", other.machine.sandbox.text())).exists());
}

#[test]
fn the_followup_limit_ends_the_chain_before_another_run_starts() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let result = rig.run(&request("", r#"{"max_followups":1,"max_seconds":900,"max_usd":1.0,"rules":{"repeat":{"calls":5}}}"#)).expect("a result");
    assert_eq!(rig.script.launched(), 2, "the third script step is never used");
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "cancelled"));
    let steering = get(&result, "steering");
    assert_eq!((number(steering, "followups"), text(steering, "ended")), (1.0, "limit: 1 of 1 follow-ups used"));
    let second = &rig.runs()[1];
    assert_eq!(text(get(event(&rig.events(&second.1), "steer.stopped"), "data"), "reason"), "limit: 1 of 1 follow-ups used");
    assert_eq!(get(get(steering, "last"), "action"), &Value::str("stopped: limit: 1 of 1 follow-ups used"));
}

#[test]
fn a_run_whose_cost_is_unknown_is_charged_its_cap_or_the_whole_budget() {
    // No price is known for the cancelled run: with no cap of its own it uses up the whole budget.
    let rig_all = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let result = rig_all.run(&request_cap(None, "", GENEROUS)).expect("a result");
    assert_eq!(rig_all.script.launched(), 1);
    let steering = get(&result, "steering");
    assert_eq!(text(steering, "ended"), "limit: $1 of $1 spent, unknown costs counted at their cap");
    assert_eq!((number(steering, "spent_usd"), number(steering, "unknown_cost_runs")), (1.0, 1.0));
    // With a cap of its own it is charged that, and the follow-up is held to what is left.
    let rig_cap = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let result = rig_cap.run(&request_cap(Some(0.4), "", GENEROUS)).expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    let steering = get(&result, "steering");
    // The cancelled run is charged its cap (0.4), the follow-up what it reported (0.02).
    assert_eq!(number(steering, "unknown_cost_runs"), 1.0);
    assert!((number(steering, "spent_usd") - 0.42).abs() < 1e-9, "{steering:?}");
    let second = &rig_cap.runs()[1];
    assert_eq!(rig_cap.input_of(&second.1).get("max_price_usd"), Some(&Value::Num(0.4)));
}

#[test]
fn a_chain_whose_time_is_spent_starts_no_follow_up_and_its_first_run_is_held_to_it() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let result = rig.run(&request_cap(Some(0.4), "", r#"{"max_followups":2,"max_seconds":5,"max_usd":1.0,"rules":{"repeat":{}}}"#)).expect("a result");
    assert_eq!(rig.script.launched(), 1);
    assert_eq!(text(get(&result, "steering"), "ended"), "limit: 5 s of the chain's 5 s left");
    assert_eq!(rig.input_of(&rig.runs()[0].1).get("time_limit_s"), Some(&Value::Num(5.0)));
}

/// The chain file's own limits are what a restarted supervisor holds: a spent limit refuses the run.
#[test]
fn a_restarted_supervisor_reads_the_limits_from_the_chain_file_and_cannot_widen_them() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done()), Step::Answer(done())]);
    let first = rig.run(&request(r#""#, GENEROUS)).expect("a result");
    assert_eq!(text(&first, "status"), "ok");
    let id = rig.chain_id();
    let chains = Chains { runtime: &rig.machine.runtime };
    // The first supervisor ended its chain; a restart may not take it up again.
    let again = format!(r#"{{"max_followups":5,"max_seconds":99999,"max_usd":99,"chain":"{id}"}}"#);
    let error = rig.run(&request("", &again)).expect_err("ended");
    assert_eq!(error.code, "steering-limit");
    assert!(error.message.ends_with("it ended (finished)"), "{}", error.message);
    // A chain that was cut off (its gateway died) has no end; the limits in the file still hold.
    let mut state = chains.load(&id).expect("the chain");
    state.ended = None;
    state.followups = 2;
    chains.save(&state).expect("saved");
    assert!(rig.run(&request("", &again)).expect_err("follow-ups used").message.ends_with("limit: 2 of 2 follow-ups used"));
    state.followups = 1;
    state.spent_usd = 1.0;
    chains.save(&state).expect("saved");
    assert!(rig.run(&request("", &again)).expect_err("spent").message.contains("limit: $1 of $1 spent"));
    state.spent_usd = 0.1;
    state.started_ms -= 2_000_000;
    chains.save(&state).expect("saved");
    assert!(rig.run(&request("", &again)).expect_err("time").message.contains("of the chain's 900 s left"));
    assert_eq!(rig.script.launched(), 2, "no refused run launched anything");
    // With room left the restarted run joins the chain as a follow-up and counts as one.
    state.started_ms += 2_000_000;
    chains.save(&state).expect("saved");
    let joined = rig.run(&request("", &again)).expect("joins");
    assert_eq!(text(&joined, "status"), "ok");
    assert_eq!(chains.load(&id).expect("chain").followups, 2);
    assert_eq!(number(get(&joined, "steering"), "followups"), 2.0);
}

/// What the owner's `cancel` leaves for a chain: its cancel file, beside the chain's state.
fn owner_stops(machine_root: &str) {
    let dir = format!("{machine_root}/state/agent-kit/model-gateway/steering");
    let id = std::fs::read_dir(&dir).expect("chains").flatten().find_map(|entry| entry.file_name().to_string_lossy().strip_suffix(".json").map(str::to_string)).expect("a chain");
    std::fs::write(format!("{dir}/{id}.cancel"), "").expect("the owner's stop");
}

#[test]
fn an_owner_cancel_that_races_the_cancelled_run_ends_the_chain_before_anything_is_stopped_or_started() {
    // The owner's cancel lands while steering's cancel is being carried out, before the supervisor looks.
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let root = rig.machine.sandbox.text();
    rig.script.on_signal(move |_| owner_stops(&root));
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    assert_eq!(rig.script.launched(), 1, "no follow-up started");
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "cancelled"));
    assert_eq!(text(get(&result, "steering"), "ended"), "cancelled by the owner");
    assert_eq!(rig.runs().len(), 1);
}

#[test]
fn an_owner_cancel_that_lands_while_the_old_run_is_confirmed_stopped_still_ends_the_chain() {
    let rig = rig_with(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())], |scripted| scripted.sandbox = Some("mg-1-1".to_string()));
    let root = rig.machine.sandbox.text();
    rig.script.on_ls(move |_| owner_stops(&root));
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    assert_eq!(rig.script.launched(), 1, "no follow-up started");
    assert_eq!(text(get(&result, "steering"), "ended"), "cancelled by the owner");
}

#[test]
fn an_owner_cancel_that_lands_while_the_followup_is_launching_stops_its_client_as_it_starts() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Loop("claude-repeat.stdout")]);
    let state = format!("{}/state/agent-kit/model-gateway/steering", rig.machine.sandbox.text());
    rig.script.before_spawn(move |index| {
        if index == 1 {
            let id = std::fs::read_dir(&state).expect("chains").flatten().find_map(|entry| entry.file_name().to_string_lossy().strip_suffix(".json").map(str::to_string)).expect("a chain");
            std::fs::write(format!("{state}/{id}.cancel"), "").expect("the owner's stop");
        }
    });
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    // The second client started and was signalled at once; there is no third.
    assert_eq!(rig.script.launched(), 2);
    assert!(rig.script.sent().contains(&(9001, 15)), "{:?}", rig.script.sent());
    assert_eq!(text(&result, "reason"), "cancelled");
    let second = &rig.runs()[1];
    assert_eq!(rig.file(&second.1, "cancel.requested").trim(), "cancelled by the owner: the steering chain was cancelled");
    assert_eq!(text(get(&result, "steering"), "ended"), "cancelled by the owner");
}

#[test]
fn a_follow_up_whose_chain_was_cancelled_before_it_attached_never_launches_a_client() {
    let rig = rig(vec![Step::Answer(done())]);
    let chains = Chains { runtime: &rig.machine.runtime };
    let asked = crate::steering::read(Some(&parse(GENEROUS).expect("JSON").clone())).expect("valid").expect("on");
    let state = chains.open(&asked, Value::Null).expect("a chain");
    chains.cancel(&state.id);
    let mut input = read_run_input(&parse(&request("", GENEROUS)).expect("JSON")).expect("input");
    input.steering.as_mut().expect("steering").chain = Some(state.id.clone());
    let command = RunCommand { runtime: &rig.machine.runtime, decision: None };
    let outcome = command.delegation_once(&input, &DelegationOptions::default()).expect("a result");
    let crate::escalation_run::Delegation::Run(escalated) = outcome else { panic!("a run") };
    assert_eq!((escalated.run.reason.as_deref(), rig.script.launched()), (Some("cancelled"), 0));
}

#[test]
fn an_old_run_that_cannot_be_confirmed_stopped_blocks_the_follow_up() {
    let rig = rig_with(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())], |scripted| scripted.stubborn = true);
    let input = read_run_input(&parse(&request("", GENEROUS)).expect("JSON")).expect("input");
    let steering = input.steering.clone().expect("steering");
    let command = RunCommand { runtime: &rig.machine.runtime, decision: None };
    let outcome = command.steered_with(&input, &DelegationOptions::default(), &steering, StopWaits { grace_ms: 60, poll_ms: 5 }).expect("a result");
    let crate::escalation_run::Delegation::Run(escalated) = outcome else { panic!("a run") };
    assert_eq!(rig.script.launched(), 1, "the follow-up did not start");
    let report = escalated.report.steering.expect("a report");
    assert_eq!(text(&report, "ended"), "stop-unconfirmed: the client's process group 9000 is still running");
    // The group was asked with SIGTERM and then killed before the supervisor gave up.
    let sent = rig.script.sent();
    assert!(sent.contains(&(9000, 15)) && sent.contains(&(9000, 9)), "{sent:?}");
}

#[test]
fn a_sandbox_that_sbx_still_lists_or_cannot_list_blocks_the_follow_up() {
    let rig = rig_with(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())], |scripted| scripted.sandbox = Some("mg-1-1".to_string()));
    *rig.script.sbx_ls.lock().expect("ls") = listing("other\nmg-1-1\n", 0);
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    assert_eq!(text(get(&result, "steering"), "ended"), "stop-unconfirmed: the sandbox mg-1-1 is still listed by sbx");
    assert_eq!(rig.script.launched(), 1);
    let (_, dir) = rig.runs().remove(0);
    let waits = StopWaits { grace_ms: 20, poll_ms: 5 };
    *rig.script.sbx_ls.lock().expect("ls") = Err("no sbx".to_string());
    assert_eq!(confirm_stopped(&rig.machine.runtime, &dir, waits), Err("sbx could not say whether the sandbox mg-1-1 is gone".to_string()));
    *rig.script.sbx_ls.lock().expect("ls") = listing("", 1);
    assert!(confirm_stopped(&rig.machine.runtime, &dir, waits).is_err());
    *rig.script.sbx_ls.lock().expect("ls") = listing("other\n", 0);
    assert_eq!(confirm_stopped(&rig.machine.runtime, &dir, waits), Ok(()));
}

#[test]
fn the_failure_rule_follows_up_a_failure_the_escalation_did_not_handle() {
    let rig = rig(vec![Step::Fail(1), Step::Answer(done())]);
    let input = request(r#","escalate":false"#, r#"{"max_followups":2,"max_seconds":900,"max_usd":1.0,"rules":{"failure":{}}}"#);
    let result = rig.run(&input).expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(rig.script.launched(), 2);
    let steering = get(&result, "steering");
    assert_eq!(number(steering, "followups"), 1.0);
    let second = &rig.runs()[1];
    assert!(rig.file(&second.1, "prompt.md").contains("stopped by the failure rule") && rig.file(&second.1, "prompt.md").contains("the run failed: exit-1"));
    assert_eq!(rig.input_of(&second.1).get("escalate"), Some(&Value::Bool(false)), "the follow-up keeps the escalation setting it had");
}

#[test]
fn a_failure_the_escalation_retried_is_not_followed_up_again() {
    // Escalation is on: the retry and the climb handle the failures, then it gives up; steering adds nothing.
    let rig = rig(vec![Step::Fail(1), Step::Fail(1), Step::Answer(done())]);
    let input = request(r#","max_attempts":2"#, r#"{"max_followups":2,"max_seconds":900,"max_usd":1.0}"#);
    let result = rig.run(&input).expect("a result");
    assert_eq!(rig.script.launched(), 2, "the retry made the second launch and steering made none");
    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(number(get(&result, "steering"), "followups"), 0.0);
    assert_eq!(text(&result, "escalation"), "exhausted");
}

fn write_override(machine_root: &str, text: &str) {
    let path = format!("{machine_root}/home/.config/agent-kit/model-gateway.json");
    std::fs::create_dir_all(std::path::Path::new(&path).parent().expect("dir")).expect("config dir");
    std::fs::write(path, text).expect("override");
}

#[test]
fn a_follow_up_the_gateway_refuses_leaves_the_run_it_followed_as_the_result() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    // The model is disabled between the runs: the follow-up is refused as any run would be.
    let root = rig.machine.sandbox.text();
    rig.script.on_signal(move |_| write_override(&root, r#"{"disabled":["claude:claude-sonnet-5-5"]}"#));
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    assert_eq!(rig.script.launched(), 1);
    assert_eq!(text(&result, "reason"), "cancelled");
    let ended = text(get(&result, "steering"), "ended").to_string();
    assert!(ended.starts_with("follow-up refused: unknown-model: claude:claude-sonnet-5-5 is disabled"), "{ended}");
    assert_eq!(text(get(event(&rig.events(&rig.runs()[0].1), "steer.stopped"), "data"), "reason"), ended);
}

#[test]
fn a_follow_up_no_client_can_start_leaves_the_run_it_followed_as_the_result() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let root = rig.machine.sandbox.text();
    rig.script.on_signal(move |_| write_override(&root, r#"{"clients":{"claude":{"binary":"claude-gone"}}}"#));
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    assert_eq!(rig.script.launched(), 1);
    assert_eq!(text(get(&result, "steering"), "ended"), "follow-up unavailable: no client model could start it");
}

#[test]
fn a_log_with_no_client_process_has_nothing_to_confirm_stopped() {
    let rig = rig(vec![]);
    let dir = format!("{}/runs/odd", rig.machine.sandbox.text());
    std::fs::create_dir_all(&dir).expect("run dir");
    let waits = StopWaits { grace_ms: 10, poll_ms: 2 };
    // A run that never started a client, and one whose log names a process id that is not a number.
    std::fs::write(format!("{dir}/events.jsonl"), "{\"type\":\"run.started\",\"data\":{}}\n").expect("log");
    assert_eq!(confirm_stopped(&rig.machine.runtime, &dir, waits), Ok(()));
    std::fs::write(format!("{dir}/events.jsonl"), "{\"type\":\"process.started\",\"data\":{\"pid\":\"x\"}}\n").expect("log");
    assert_eq!(confirm_stopped(&rig.machine.runtime, &dir, waits), Ok(()));
    assert_eq!(confirm_stopped(&rig.machine.runtime, &format!("{dir}/missing"), waits), Ok(()));
}

#[test]
fn a_first_run_the_gateway_refuses_is_the_callers_error_and_the_chain_says_it_never_started() {
    let rig = rig(vec![]);
    let error = rig.run(&request("", GENEROUS).replace(r#""client":"claude""#, r#""client":"agy""#)).expect_err("refused");
    assert_eq!(error.code, "unknown-model");
    let chains = Chains { runtime: &rig.machine.runtime };
    assert_eq!(chains.load(&rig.chain_id()).expect("chain").ended.as_deref(), Some("no run started"));
}

#[test]
fn a_chain_state_that_cannot_be_read_or_written_ends_the_chain_without_a_follow_up() {
    // The chain file is replaced by a directory while the first run goes, so it can be neither read nor saved.
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let steps = Arc::clone(&rig.script);
    let dir = format!("{}/state/agent-kit/model-gateway/steering", rig.machine.sandbox.text());
    let breaker = std::thread::spawn(move || {
        let started = Instant::now();
        while !steps.sent().iter().any(|(_, signal)| *signal == 15) && started.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let id = std::fs::read_dir(&dir).expect("chains").flatten().find_map(|entry| entry.file_name().to_string_lossy().strip_suffix(".json").map(str::to_string)).expect("a chain");
        std::fs::remove_file(format!("{dir}/{id}.json")).expect("removed");
        std::fs::create_dir(format!("{dir}/{id}.json")).expect("a directory in its place");
    });
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    breaker.join().expect("breaker");
    assert_eq!(rig.script.launched(), 1);
    assert_eq!(text(get(&result, "steering"), "ended"), "state-unreadable");
}

#[test]
fn a_chain_state_that_cannot_be_saved_before_the_follow_up_ends_the_chain() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    let steps = Arc::clone(&rig.script);
    let dir = format!("{}/state/agent-kit/model-gateway/steering", rig.machine.sandbox.text());
    // Once the old run is stopped the directory is made read-only, so the count of the follow-up cannot be saved.
    let locker = std::thread::spawn(move || {
        use std::os::unix::fs::PermissionsExt;
        let started = Instant::now();
        while !steps.sent().iter().any(|(_, signal)| *signal == 15) && started.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("locked");
        dir
    });
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    let dir = locker.join().expect("locker");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("unlocked");
    }
    assert_eq!(rig.script.launched(), 1);
    assert!(text(get(&result, "steering"), "ended").starts_with("state-unwritable"), "{:?}", get(&result, "steering"));
}

#[test]
fn a_batch_s_own_steering_is_the_default_of_each_delegation_that_names_none() {
    let batch = |steering: &str, delegation: &str| format!(r#"{{"workflow":"w","steering":{steering},"delegations":[{{"id":"a","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p"{delegation}}}]}}"#);
    let read = |text: &str| crate::batch::read_batch_input(&parse(text).expect("JSON"), 10.0);
    let inherited = read(&batch(GENEROUS, "")).expect("valid");
    assert_eq!(inherited.delegations[0].input.steering.as_ref().map(|steering| steering.max_followups), Some(2));
    let own = read(&batch(GENEROUS, r#","steering":{"max_followups":1,"max_seconds":60,"max_usd":0.5}"#)).expect("valid");
    assert_eq!(own.delegations[0].input.steering.as_ref().map(|steering| steering.max_followups), Some(1));
    let off = read(&batch(GENEROUS, r#","steering":{"enabled":false}"#)).expect("valid");
    assert!(off.delegations[0].input.steering.is_none());
    let none = read(r#"{"workflow":"w","delegations":[{"id":"a","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p"}]}"#).expect("valid");
    assert!(none.delegations[0].input.steering.is_none());
    let error = read(&batch(r#"{"max_followups":1,"max_seconds":60,"max_usd":1,"chain":"x"}"#, "")).expect_err("a chain");
    assert_eq!(error.message, "a batch's steering is the default of its delegations and cannot name a chain");
    assert_eq!(read(&batch("[]", "")).expect_err("not an object").message, "delegation a: steering must be an object");
}

#[test]
fn the_owner_s_cancel_of_a_finished_run_of_a_chain_stops_the_chain_and_its_current_run() {
    use crate::run_cancel::{cancel_with, CancelWaits};
    let rig = rig(vec![Step::Answer(done())]);
    let chains = Chains { runtime: &rig.machine.runtime };
    let asked = crate::steering::read(Some(&parse(GENEROUS).expect("JSON"))).expect("valid").expect("on");
    let state = chains.open(&asked, Value::Null).expect("a chain");
    let result = rig.run(&request("", GENEROUS)).expect("a result");
    let finished = text(&result, "run_id").to_string();
    // Two runs of this chain: the finished one, and a later one that is the chain's current run.
    let runs = rig.runs();
    let dir = &runs[0].1;
    std::fs::write(format!("{dir}/steering.chain"), format!("{}\n", state.id)).expect("pointer");
    let current_dir = format!("{}/runs/current", rig.machine.sandbox.text());
    std::fs::create_dir_all(&current_dir).expect("dir");
    let mut seen = chains.load(&state.id).expect("chain");
    seen.current = Some(("current".to_string(), current_dir));
    chains.save(&seen).expect("saved");
    let waits = CancelWaits { grace_ms: 20, finish_ms: 40, poll_ms: 5 };
    let mut input = Object::new();
    input.set("run", Value::str(&finished));
    let answer = cancel_with(&input, &rig.machine.runtime, waits).expect("cancel");
    assert_eq!(get(&answer, "finished"), &Value::Bool(true));
    assert!(chains.cancelled(&state.id), "the chain is stopped even though the run had finished");
    // A second cancel finds the chain already stopped and does it no more.
    assert!(cancel_with(&input, &rig.machine.runtime, waits).is_ok());
}

#[test]
fn a_run_that_is_not_in_a_chain_cancels_as_it_always_did() {
    let rig = rig(vec![Step::Answer(done())]);
    let result = rig.plain();
    let mut input = Object::new();
    input.set("run", Value::str(text(&result, "run_id")));
    let runtime: &Runtime = &rig.machine.runtime;
    let answer = crate::run_cancel::cancel_with(&input, runtime, crate::run_cancel::CancelWaits { grace_ms: 10, finish_ms: 20, poll_ms: 5 }).expect("cancel");
    assert_eq!(text(&answer, "note"), "the run had already finished");
}

#[test]
fn the_stall_policys_own_cancel_counts_as_a_stall_when_the_stall_rule_is_on() {
    let rig = rig(vec![Step::Stalled, Step::Answer(done())]);
    let root = rig.machine.sandbox.text();
    // The marker the built-in stall cancel leaves, written where the run's directory is.
    rig.script.on_signal(move |_| {
        let runs = format!("{root}/state/agent-kit/model-gateway/runs");
        let dir = std::fs::read_dir(runs).expect("runs").flatten().next().expect("a run").path();
        std::fs::write(dir.join("cancel.requested"), "cancelled by the stall policy: the client wrote nothing for 540 s\n").expect("marker");
    });
    let result = rig.run(&request("", r#"{"max_followups":1,"max_seconds":900,"max_usd":1.0,"rules":{"stall":{}}}"#)).expect("a result");
    assert_eq!((text(&result, "status"), rig.script.launched()), ("ok", 2));
    let second = &rig.runs()[1];
    assert!(rig.file(&second.1, "prompt.md").contains("stopped by the stall rule"));
    // With the stall rule off, the same cancel is nobody's to follow up.
    let off = rig_with(vec![Step::Stalled, Step::Answer(done())], |_| {});
    let root = off.machine.sandbox.text();
    off.script.on_signal(move |_| {
        let runs = format!("{root}/state/agent-kit/model-gateway/runs");
        let dir = std::fs::read_dir(runs).expect("runs").flatten().next().expect("a run").path();
        std::fs::write(dir.join("cancel.requested"), "cancelled by the stall policy: the client wrote nothing for 540 s\n").expect("marker");
    });
    let result = off.run(&request("", r#"{"max_followups":1,"max_seconds":900,"max_usd":1.0,"rules":{"repeat":{}}}"#)).expect("a result");
    assert_eq!((text(&result, "reason"), off.script.launched()), ("cancelled", 1));
}

/// A run directory whose log names a client process, with the start time the runner recorded for it (or none).
fn logged_client(rig: &Rig, pid: u32, start_id: Option<&str>) -> String {
    let dir = format!("{}/runs/old-{pid}", rig.machine.sandbox.text());
    std::fs::create_dir_all(&dir).expect("run dir");
    let start = start_id.map(|id| format!(r#","start_id":"{id}""#)).unwrap_or_default();
    std::fs::write(format!("{dir}/events.jsonl"), format!("{{\"type\":\"process.started\",\"data\":{{\"pid\":{pid}{start}}}}}\n")).expect("log");
    dir
}

fn old_run(stubborn: bool) -> Rig {
    let rig = rig_with(vec![], |scripted| scripted.stubborn = stubborn);
    rig.script.running.lock().expect("running").insert(9000);
    rig
}

const WAITS: StopWaits = StopWaits { grace_ms: 30, poll_ms: 5 };

#[test]
fn a_group_that_is_the_clients_is_stopped_with_sigterm_and_nothing_else_is_signalled() {
    let rig = old_run(false);
    let dir = logged_client(&rig, 9000, Some("fake-9000"));
    assert_eq!(confirm_stopped(&rig.machine.runtime, &dir, WAITS), Ok(()));
    assert_eq!(rig.script.sent(), vec![(9000, 15)]);
}

#[test]
fn a_reused_id_is_never_signalled() {
    let rig = old_run(true);
    rig.script.identity_is(|_, _| Identity::Known("another-process".to_string()));
    let dir = logged_client(&rig, 9000, Some("fake-9000"));
    assert_eq!(confirm_stopped(&rig.machine.runtime, &dir, WAITS), Ok(()));
    assert_eq!(rig.script.sent(), vec![]);
}

#[test]
fn an_id_reused_between_sigterm_and_sigkill_gets_no_sigkill() {
    let rig = old_run(true);
    rig.script.identity_is(|_, sent| Identity::Known(if sent == 0 { "fake-9000" } else { "another-process" }.to_string()));
    let dir = logged_client(&rig, 9000, Some("fake-9000"));
    assert_eq!(confirm_stopped(&rig.machine.runtime, &dir, WAITS), Ok(()));
    assert_eq!(rig.script.sent(), vec![(9000, 15)]);
}

#[test]
fn a_start_time_that_is_missing_or_unreadable_proves_nothing_and_nothing_is_signalled() {
    let old = old_run(true);
    let dir = logged_client(&old, 9000, None);
    let error = confirm_stopped(&old.machine.runtime, &dir, WAITS).expect_err("an old log");
    assert!(error.contains("holds no start time"), "{error}");
    assert_eq!(old.script.sent(), vec![]);
    let unreadable = old_run(true);
    unreadable.script.identity_is(|_, _| Identity::Unknown);
    let dir = logged_client(&unreadable, 9000, Some("fake-9000"));
    assert!(confirm_stopped(&unreadable.machine.runtime, &dir, WAITS).expect_err("unreadable").contains("cannot be read"));
    assert_eq!(unreadable.script.sent(), vec![]);
    // Proof lost after the signals: the group is still there and no longer shown to be the client's.
    let late = old_run(true);
    late.script.identity_is(|_, sent| if sent < 2 { Identity::Known("fake-9000".to_string()) } else { Identity::Unknown });
    let dir = logged_client(&late, 9000, Some("fake-9000"));
    assert!(confirm_stopped(&late.machine.runtime, &dir, WAITS).expect_err("lost").contains("cannot be read"));
    assert_eq!(late.script.sent(), vec![(9000, 15), (9000, 9)]);
}

#[test]
fn a_group_that_outlives_its_leader_is_still_stopped() {
    // No process holds the id, but the group does: the id cannot belong to another process while it does.
    let rig = old_run(false);
    rig.script.identity_is(|_, _| Identity::Absent);
    let dir = logged_client(&rig, 9000, Some("fake-9000"));
    assert_eq!(confirm_stopped(&rig.machine.runtime, &dir, WAITS), Ok(()));
    assert_eq!(rig.script.sent(), vec![(9000, 15)]);
    // And one that ignores both signals is reported, not assumed gone.
    let stubborn = old_run(true);
    stubborn.script.identity_is(|_, _| Identity::Absent);
    let dir = logged_client(&stubborn, 9000, Some("fake-9000"));
    assert_eq!(confirm_stopped(&stubborn.machine.runtime, &dir, WAITS), Err("the client's process group 9000 is still running".to_string()));
    assert_eq!(stubborn.script.sent(), vec![(9000, 15), (9000, 9)]);
}

#[test]
fn the_start_time_of_each_client_is_in_the_log_the_follow_up_is_stopped_against() {
    let rig = rig(vec![Step::Loop("claude-repeat.stdout"), Step::Answer(done())]);
    rig.run(&request("", GENEROUS)).expect("a result");
    let first = rig.events(&rig.runs()[0].1);
    assert_eq!(text(get(event(&first, "process.started"), "data"), "start_id"), "fake-9000");
}
