//! A gateway stopped while a client runs passes the stop on to the client's process group, says so, and starts
//! nothing after it. It runs in its own test binary, since the stop is a real SIGTERM to this process.

use model_gateway::adapters::process::{SystemProcess, KILL_GRACE_MS};
use model_gateway::ports::{LaunchWatch, Process, ProcessCommand, Stream};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long the client has to start, and to end once the gateway is stopped: generous on purpose, since a machine
/// running several builds at once takes as long as it takes, and the test reads the client's end signal only
/// once the client itself has ended.
const LIMIT: Duration = Duration::from_secs(60);

/// Waits until `done` holds, failing with `what` once `LIMIT` passes, so a client that never gets there fails the
/// test instead of hanging it.
fn wait_until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        let waited = started.elapsed();
        assert!(waited < LIMIT, "waited {waited:?} for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[derive(Default)]
struct Watch {
    pid: AtomicU32,
    notes: Mutex<Vec<String>>,
}

impl LaunchWatch for Watch {
    fn spawned(&self, pid: u32) {
        self.pid.store(pid, Ordering::SeqCst);
    }
    fn output(&self, _stream: Stream, _chunk: &[u8]) {}
    fn note(&self, text: &str) {
        self.notes.lock().expect("notes").push(text.to_string());
    }
}

#[test]
fn a_stopped_gateway_stops_its_client_and_starts_nothing_after() {
    let process = SystemProcess { env: HashMap::from([("PATH".to_string(), std::env::var("PATH").unwrap_or_default())]) };
    let watch = Watch::default();
    // The shell hands its own process over to a `sleep`, so the group's leader is one program with no child to
    // wait on and no status of its own to end with: the end signal read below is the SIGTERM whatever the load,
    // where a shell waiting on a child can leave with that child's status once the child is gone.
    let command = ProcessCommand::new("sh", &["-c", "exec sleep 30"]);
    let launched = std::thread::scope(|scope| {
        scope.spawn(|| {
            // The stop goes in once the client runs, and the client's own end is what the test waits for next:
            // nothing here is timed by a sleep of a fixed length.
            wait_until("the client to start", || watch.pid.load(Ordering::SeqCst) != 0);
            let pid = watch.pid.load(Ordering::SeqCst);
            let status = std::process::Command::new("kill").args(["-TERM", &std::process::id().to_string()]).status().expect("kill runs");
            assert!(status.success());
            wait_until("the client to end", || !process.is_alive(pid));
        });
        // The grace the gateway itself gives a client after SIGTERM: a limit of a few hundred milliseconds would let
        // a loaded machine SIGKILL a client it had not scheduled yet, which reads as SIGKILL, not SIGTERM.
        process.watch_with_grace(&command, KILL_GRACE_MS, &watch).expect("the shell starts")
    });
    assert_eq!(launched.ending.cancelled_by, Some(15));
    assert_eq!(launched.ending.signal, Some(15));
    assert!(!launched.result.timed_out);
    assert!(watch.notes.lock().expect("notes").iter().any(|note| note.contains("stopped by SIGTERM")));
    let refused = process.watch_with_grace(&command, KILL_GRACE_MS, &watch).expect_err("refused");
    assert_eq!(refused, "spawn sh refused: the gateway was stopped by SIGTERM");
}
