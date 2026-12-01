//! How a quote is matched against the packet, and which categories the decisions stage judges as decision gaps.

use crate::evidence::{check_evidence, index_packet, PacketIndex, PacketText};
use crate::findings::{Evidence, FindingBody};

const SUMMARY: &str = "Leases last 15-20 minutes. Each Contributor Token has a cap on active Claims (default 12, set per Project); a Claim with no renew or\nAttempt within 2 minutes expires. The owner's \"Done Rule\" decides when an item is done.";

fn packet() -> PacketIndex {
    let files = vec![
        PacketText { path: "artifact/decision-summary.md".to_string(), kind: "artifact".to_string(), text: SUMMARY.to_string(), window: None },
        PacketText { path: "feature/feature.md".to_string(), kind: "feature".to_string(), text: "Hand out work items to agents.".to_string(), window: None },
    ];
    index_packet(&files, &[])
}

fn quote(value: &str) -> Evidence {
    Evidence { kind: "quote".to_string(), value: value.to_string(), file: Some("artifact/decision-summary.md".to_string()) }
}

fn scenario() -> Evidence {
    Evidence { kind: "input".to_string(), value: "An agent claims X at 10:00 and starts a 4-minute build.".to_string(), file: None }
}

fn finding(category: &str, evidence: Vec<Evidence>) -> FindingBody {
    FindingBody {
        severity: "major".to_string(),
        category: category.to_string(),
        location: "summary line 8".to_string(),
        claim: "Which timer ends a Claim?".to_string(),
        evidence,
        suggestion: None,
        check: Some(category.to_string()),
    }
}

fn verdict_code(body: &FindingBody) -> Option<String> {
    check_evidence(body, "decisions", &packet(), Some("gap-critic")).map(|verdict| verdict.reason_code)
}

#[test]
fn a_quote_that_capitalises_the_first_letter_of_a_sentence_is_found() {
    let body = finding("unasked-question", vec![quote("A Claim with no renew or Attempt within 2 minutes expires."), scenario()]);
    assert_eq!(verdict_code(&body), None);
}

#[test]
fn a_quote_with_curly_quotation_marks_matches_straight_ones() {
    let body = finding("unasked-question", vec![quote("The owner\u{2019}s \u{201C}Done Rule\u{201D} decides"), scenario()]);
    assert_eq!(verdict_code(&body), None);
}

#[test]
fn a_quote_with_a_typographic_dash_matches_a_hyphen() {
    let body = finding("unasked-question", vec![quote("Leases last 15\u{2013}20 minutes"), scenario()]);
    assert_eq!(verdict_code(&body), None);
}

#[test]
fn the_marks_a_critic_wraps_a_quote_in_are_ignored() {
    let body = finding("unasked-question", vec![quote("\"default 12, set per Project\"."), scenario()]);
    assert_eq!(verdict_code(&body), None);
}

#[test]
fn an_elided_quote_matches_when_every_piece_occurs_in_order() {
    let body = finding("unasked-question", vec![quote("Each Contributor Token \u{2026} within 2 minutes expires"), scenario()]);
    assert_eq!(verdict_code(&body), None);
}

#[test]
fn an_elided_quote_whose_pieces_are_out_of_order_is_fabricated() {
    let body = finding("unasked-question", vec![quote("within 2 minutes expires ... Each Contributor Token"), scenario()]);
    assert_eq!(verdict_code(&body).as_deref(), Some("fabricated-evidence"));
}

#[test]
fn a_quote_the_packet_does_not_hold_is_still_fabricated() {
    let body = finding("unasked-question", vec![quote("A Claim expires after 15 minutes."), scenario()]);
    assert_eq!(verdict_code(&body).as_deref(), Some("fabricated-evidence"));
}

#[test]
fn a_lens_finding_at_the_decisions_stage_is_judged_as_a_decision_gap() {
    for category in ["failure-mode", "integration"] {
        let body = finding(category, vec![quote("a Claim with no renew or Attempt within 2 minutes expires"), scenario()]);
        assert_eq!(verdict_code(&body), None, "{category}");
    }
}

#[test]
fn a_lens_finding_without_a_scenario_is_still_a_hint() {
    let body = finding("failure-mode", vec![quote("a Claim with no renew or Attempt within 2 minutes expires")]);
    assert_eq!(verdict_code(&body).as_deref(), Some("no-scenario"));
}

#[test]
fn a_category_outside_the_decision_gaps_is_not_a_decision_gap() {
    let body = finding("security", vec![quote("a Claim with no renew or Attempt within 2 minutes expires"), scenario()]);
    assert_eq!(verdict_code(&body).as_deref(), Some("not-a-decision-gap"));
}
