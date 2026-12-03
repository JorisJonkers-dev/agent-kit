//! OpenCode, `run --format json`: one event per line. `text` holds a whole text part, `tool_use` a tool part with
//! its state (written once the tool is `completed` or `error`), `step_finish` the step's dollars and tokens (the
//! cache counted apart from the input, reasoning billed as output, as `open_code_output` counts them), `error` an
//! error the client reports, and `retry` a request the provider refused and the client waits to send again.

use super::{clip, diagnostic, harness_error, message, number, object_of, text, text_in, tool_finished, tool_started, usage, AdapterEvent, Mapper, Stop, LINE_CHARS, MESSAGE_CHARS};
use crate::json::Object;

/// What the run's result calls a model the provider will not serve now.
const RATE_LIMITED: &str = "rate-limited";

/// The member a `retry` event names the wait before its next try in.
const RETRY_AFTER: &str = "retryAfterMs";

pub struct OpenCode {
    /// How long a client may be silent before the stall policy cancels the run: a wait past it is not worth sitting
    /// through.
    stall_ms: u64,
    /// What the provider said that ends the attempt, for the runner to take.
    stop: Option<Stop>,
}

impl Default for OpenCode {
    fn default() -> Self {
        OpenCode { stall_ms: (crate::stall::DEFAULT_THRESHOLD_S * 1000.0) as u64, stop: None }
    }
}

impl Mapper for OpenCode {
    fn map(&mut self, event: &Object) -> Option<Vec<AdapterEvent>> {
        let part = object_of(event, "part");
        match text(event, "type")? {
            "step_start" => Some(Vec::new()),
            "text" => Some(vec![message("assistant", "text", text(&part, "text").unwrap_or_default())]),
            "reasoning" => Some(vec![message("assistant", "thinking", text(&part, "text").unwrap_or_default())]),
            "tool_use" => {
                let state = object_of(&part, "state");
                let (id, name) = (text(&part, "callID").or_else(|| text(&part, "id")).unwrap_or_default(), text(&part, "tool").unwrap_or_default());
                let mut events = vec![tool_started(id, name, state.get("input").unwrap_or(&crate::json::Value::Null))];
                if let Some(status @ ("completed" | "error")) = text(&state, "status") {
                    events.push(tool_finished(id, name, status == "completed", text(&state, "output").or_else(|| text(&state, "error")).unwrap_or_default()));
                }
                Some(events)
            }
            "step_finish" => {
                let tokens = object_of(&part, "tokens");
                let cache = object_of(&tokens, "cache");
                let input = number(&tokens, "input") + number(&cache, "read") + number(&cache, "write");
                let output = number(&tokens, "output") + number(&tokens, "reasoning");
                Some(vec![usage(input, output, number(&cache, "read"), Some(number(&part, "cost")).filter(|cost| *cost > 0.0))])
            }
            "error" => Some(vec![harness_error(text_in(event, &["error", "data", "message"]).or_else(|| text_in(event, &["error", "name"])).unwrap_or("the client reported an error"))]),
            "retry" => Some(self.retry(event)),
            _ => None,
        }
    }

    fn stall_ms(&mut self, stall_ms: u64) {
        self.stall_ms = stall_ms;
    }

    fn stop(&mut self) -> Option<Stop> {
        self.stop.take()
    }
}

impl OpenCode {
    /// A `retry` line: the provider refused a request and the client waits to send it again. A refusal that says the
    /// provider is out of allowance for now (`provider.rate-limit`, HTTP 429, `all_deployments_in_cooldown`), or a
    /// wait longer than the stall threshold — which the stall policy would cancel the run for anyway — ends the
    /// attempt now: the client is stopped and the run finishes `rate-limited` with the provider's own words. A wait
    /// the provider says will pass is only noted.
    fn retry(&mut self, event: &Object) -> Vec<AdapterEvent> {
        let said = said_of(event);
        if crate::run::says_rate_limited(&said) || status_of(event) == Some(429.0) || number(event, RETRY_AFTER) > self.stall_ms as f64 {
            self.stop = Some(Stop { reason: RATE_LIMITED, text: clip(&said, MESSAGE_CHARS) });
            vec![harness_error(&said)]
        } else {
            vec![diagnostic(&format!("the client waits {} ms before it tries again: {}", number(event, RETRY_AFTER), clip(&said, LINE_CHARS)))]
        }
    }
}

/// The words a `retry` event gives for the refusal: the message of its error, else the message or the name the error
/// itself carries, else nothing.
fn said_of(event: &Object) -> String {
    let error = object_of(event, "error");
    let data = object_of(&error, "data");
    let said = text(&data, "message").or_else(|| text(&error, "message")).or_else(|| text(&error, "name")).unwrap_or_default();
    said.to_string()
}

/// The HTTP status a `retry` event's error names, on its data or on the error itself; `None` when it names none.
fn status_of(event: &Object) -> Option<f64> {
    let error = object_of(event, "error");
    let data = object_of(&error, "data");
    let status = crate::run::count(data.get("statusCode").or_else(|| error.get("statusCode")));
    (status > 0.0).then_some(status)
}
