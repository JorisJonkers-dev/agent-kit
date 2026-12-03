//! Tests for the machine's opt-in that lets an employer repository reach the employer's own clients: how the override
//! states it, every way it is refused, and that the shipped defaults can never state it.

use super::machine::DEFAULTS;
use crate::config::GatewayConfig;
use crate::config_parse::{apply_override, parse_defaults};
use crate::employer::{EmployerAccess, EMPLOYER_CLIENTS};
use crate::error::GatewayError;
use crate::json::parse;

fn defaults() -> GatewayConfig {
    parse_defaults(&parse(DEFAULTS).expect("JSON")).expect("the test defaults")
}

/// The test defaults with an override whose `settings.employer_repositories` is `value`.
fn with_opt_in(base: &GatewayConfig, value: &str) -> Result<GatewayConfig, GatewayError> {
    apply_override(base, &parse(&format!(r#"{{"settings": {{"employer_repositories": {value}}}}}"#)).expect("JSON"))
}

fn refused(value: &str) -> String {
    let error = with_opt_in(&defaults(), value).expect_err("refused");
    assert_eq!(error.code, "invalid-config", "{value}");
    error.message
}

fn access(clients: &[&str], code: bool, history: bool) -> Option<EmployerAccess> {
    Some(EmployerAccess { clients: clients.iter().map(|client| client.to_string()).collect(), code, history })
}

#[test]
fn the_opt_in_is_off_unless_the_override_states_it() {
    assert_eq!(defaults().settings.employer_repositories, None);
    assert_eq!(apply_override(&defaults(), &parse(r#"{"settings": {"plan_warning_ratio": 0.5}}"#).expect("JSON")).expect("merged").settings.employer_repositories, None);
    // An object that names no organisation turns it off.
    assert_eq!(with_opt_in(&defaults(), "{}").expect("merged").settings.employer_repositories, None);
}

#[test]
fn the_opt_in_names_the_employer_clients_and_whether_code_and_history_go() {
    let on = with_opt_in(&defaults(), r#"{"nedap": {"clients": ["codex", "claude"], "code": true}}"#).expect("merged");
    assert_eq!(on.settings.employer_repositories, access(&["codex", "claude"], true, false), "history is false when left out");
    let all = with_opt_in(&defaults(), r#"{"nedap": {"clients": ["claude"], "code": false, "history": true}}"#).expect("merged");
    assert_eq!(all.settings.employer_repositories, access(&["claude"], false, true));
    // A later override that does not name it keeps it; one that names no organisation turns it off.
    assert_eq!(apply_override(&on, &parse("{}").expect("JSON")).expect("merged").settings.employer_repositories, on.settings.employer_repositories);
    assert_eq!(with_opt_in(&on, "{}").expect("merged").settings.employer_repositories, None);
}

#[test]
fn the_opt_in_reaches_a_client_only_when_it_is_both_an_employer_client_and_listed() {
    let listed = EmployerAccess { clients: vec!["claude".to_string(), "claude-personal".to_string()], code: true, history: false };
    assert!(listed.reaches("claude"));
    assert!(!listed.reaches("codex"), "an employer client the opt-in does not list");
    assert!(!listed.reaches("claude-personal"), "listed, but not an employer client");
    assert!(EMPLOYER_CLIENTS.iter().all(|client| !client.contains("personal")));
}

#[test]
fn an_opt_in_that_names_a_client_outside_the_employer_set_is_an_error_and_not_ignored() {
    for client in ["claude-personal", "opencode", "vibe", "hermes", "agy", "mystery"] {
        let message = refused(&format!(r#"{{"nedap": {{"clients": ["codex", "{client}"], "code": true}}}}"#));
        assert_eq!(
            message,
            format!("settings.employer_repositories.nedap.clients names {client}, which is not one of the employer's clients (codex, claude): an employer repository never reaches any other")
        );
    }
}

#[test]
fn an_opt_in_of_the_wrong_shape_is_an_error_naming_the_field() {
    assert_eq!(refused("true"), "settings.employer_repositories must be an object keyed by the employer's GitHub organisation (nedap)");
    assert_eq!(refused(r#"{"acme": {"clients": ["codex"], "code": true}}"#), "settings.employer_repositories.acme is not an employer organisation; choose from nedap");
    assert_eq!(refused(r#"{"nedap": ["codex"]}"#), "settings.employer_repositories.nedap must be an object with clients, code and history");
    assert_eq!(refused(r#"{"nedap": {"clients": ["codex"], "code": true, "push": true}}"#), "settings.employer_repositories.nedap.push is not a field an employer opt-in has; choose from clients, code, history");
    assert_eq!(refused(r#"{"nedap": {"code": true}}"#), "settings.employer_repositories.nedap.clients must be a list of non-empty strings");
    assert_eq!(refused(r#"{"nedap": {"clients": "codex", "code": true}}"#), "settings.employer_repositories.nedap.clients must be a list of non-empty strings");
    assert_eq!(refused(r#"{"nedap": {"clients": ["codex"]}}"#), "settings.employer_repositories.nedap.code must be true or false");
    assert_eq!(refused(r#"{"nedap": {"clients": ["codex"], "code": "yes"}}"#), "settings.employer_repositories.nedap.code must be true or false");
    assert_eq!(refused(r#"{"nedap": {"clients": ["codex"], "code": true, "history": 1}}"#), "settings.employer_repositories.nedap.history must be true or false");
}

#[test]
fn the_shipped_defaults_can_never_opt_in() {
    for value in ["{}", r#"{"nedap": {"clients": ["codex"], "code": true}}"#] {
        let text = DEFAULTS.replacen(r#""summary_max_chars": 1500"#, &format!(r#""summary_max_chars": 1500, "employer_repositories": {value}"#), 1);
        assert_ne!(text, DEFAULTS);
        let error = parse_defaults(&parse(&text).expect("JSON")).expect_err("refused");
        assert_eq!((error.code.as_str(), error.message.as_str()), ("invalid-config", "settings.employer_repositories is the machine's own opt-in: the shipped defaults never set it"));
    }
}
