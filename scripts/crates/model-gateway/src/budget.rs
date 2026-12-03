// SPDX-License-Identifier: GPL-3.0-only
//! A workflow's spend cap: what its ledger lines say it has cost, and the refusal that stops the next run, retry,
//! climb or repair round once the cap is reached.
//!
//! The figure is read from the ledger, never from a caller's own tally: a repair round, a cancelled attempt and a
//! pricier model each leave a line of their own, so a sum kept beside the ledger drifts under what was really spent
//! (#1144). A run already in flight is not stopped; the cap is read before every launch.

use crate::caps;
use crate::error::GatewayError;
use crate::json::Value;
use crate::ledger::LedgerEntry;

/// The code a workflow's spend cap refuses a run with.
pub const EXCEEDED: &str = "budget-exceeded";

/// A workflow under a spend cap, with what its ledger lines say its runs cost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spend {
    pub cap_usd: f64,
    pub spent_usd: f64,
}

impl Spend {
    /// What `entries` say workflow `workflow` has spent, held against `cap_usd`.
    pub fn of(entries: &[LedgerEntry], workflow: &str, cap_usd: f64) -> Spend {
        Spend { cap_usd, spent_usd: spent(entries, workflow) }
    }

    /// Whether the cap is reached: the moment no further run, retry, climb or repair round of it may start.
    pub fn reached(&self) -> bool {
        self.spent_usd >= self.cap_usd
    }

    /// The refusal's one line, naming the workflow, what it has spent and its cap.
    pub fn message(&self, workflow: &str) -> String {
        format!(
            "workflow {workflow} has spent {} of its {} budget: no run, retry, climb or repair round of it starts once the cap is reached",
            caps::usd(self.spent_usd),
            caps::usd(self.cap_usd)
        )
    }
}

/// What the ledger says one workflow's runs cost: the sum of `cost_usd` on its run lines, rounded as the caps count.
/// A reservation holds nothing yet and a settlement only repeats a line, so neither is counted here.
pub fn spent(entries: &[LedgerEntry], workflow: &str) -> f64 {
    let costs = caps::run_records(entries).into_iter().filter(|record| record.workflow == workflow).map(|record| record.cost_usd);
    caps::round(costs.sum(), 6)
}

/// The refusal that stops the next step of `workflow` when its ledger lines have reached `cap_usd`, or `Ok` when
/// the workflow has room left.
pub fn require_room(entries: &[LedgerEntry], workflow: &str, cap_usd: f64) -> Result<(), GatewayError> {
    let spend = Spend::of(entries, workflow, cap_usd);
    if spend.reached() {
        return Err(GatewayError::new(EXCEEDED, spend.message(workflow)));
    }
    Ok(())
}

/// A spend cap as a caller names it: a number above 0, or nothing at all.
pub fn read_cap(value: Option<&Value>, name: &str) -> Result<Option<f64>, GatewayError> {
    match value {
        None => Ok(None),
        Some(Value::Num(cap)) if cap.is_finite() && *cap > 0.0 => Ok(Some(*cap)),
        Some(_) => Err(GatewayError::invalid_input(format!("{name} must be a number above 0"))),
    }
}
