//! The health a provider's own refusal leaves on a model: a free model whose provider will not serve free use
//! (the upstream asks for a credit card, or says payment is required) cannot run, however the catalogue marks it.
//! The refusal is reported as the model being unavailable, in plain words, for a short while, so the
//! next runs move on at once instead of each failing with a bare `auth`.

/// How long a provider's refusal stands before the model is tried again: one hour, in milliseconds.
pub const TTL_MS: i64 = 3_600_000;

/// What a refusal's plain-words detail opens with.
pub const MARK: &str = "the provider refused free use";

/// The upstream phrases (lower case) that say it will not serve a model until billing is set up, each with the plain
/// words kept for it. Only these fixed words are ever stored or printed: never the upstream's own line, which can
/// carry paths, hostnames, account or request ids and key material.
pub const PHRASES: [(&str, &str); 3] = [
    ("credit card", "the provider requires a payment method for free use"),
    ("add a payment method", "the provider requires a payment method for free use"),
    ("payment required", "the provider requires payment for free use"),
];

/// The plain-words detail of a billing refusal found in the text a client printed, or in an HTTP 402 status, or `None`
/// when it holds none: one short line made of a recognised phrase and the status, nothing the client printed beyond that.
pub fn billing_refusal(text: &str, status: Option<u16>) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let said = PHRASES.iter().find(|(needle, _)| lower.contains(needle)).map(|(_, said)| *said);
    let status = status.filter(|status| *status == 402);
    let said = match (said, status) {
        (None, None) => return None,
        (None, Some(_)) => "the provider answered payment required",
        (Some(said), _) => said,
    };
    Some(match status {
        Some(status) => format!("{MARK}: {said} (HTTP {status})"),
        None => format!("{MARK}: {said}"),
    })
}
