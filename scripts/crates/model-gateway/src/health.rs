//! The health a provider's own refusal leaves on a model: a free model whose provider will not serve free use
//! (the upstream asks for a credit card, or says payment is required) cannot run, however the catalogue marks it.
//! The refusal is reported as the model being unavailable, in the provider's own words, for a short while, so the
//! next runs move on at once instead of each failing with a bare `auth`.

/// How long a provider's refusal stands before the model is tried again: one hour, in milliseconds.
pub const TTL_MS: i64 = 3_600_000;

/// What a refusal's plain-words detail opens with, so a listing can tell it from any other unavailable answer.
pub const MARK: &str = "the provider refused free use";

/// Lower case phrases an upstream uses when it will not serve a model until billing is set up.
pub const NEEDLES: [&str; 3] = ["credit card", "payment required", "add a payment method"];

/// The plain-words detail of a billing refusal found in the text a client printed, or `None` when it holds none.
/// It keeps the upstream's own sentence: the part of the line after the exception's name, cut to 240 characters.
pub fn billing_refusal(text: &str) -> Option<String> {
    let line = text.lines().find(|line| {
        let lower = line.to_ascii_lowercase();
        NEEDLES.iter().any(|needle| lower.contains(needle))
    })?;
    let said = line.split_once(" - ").map_or(line, |(_, rest)| rest).trim();
    let said: String = said.chars().take(240).collect();
    Some(format!("{MARK}: {said}"))
}

/// Whether a detail is the plain-words refusal [`billing_refusal`] wrote.
pub fn is_provider_refusal(detail: &str) -> bool {
    detail.contains(MARK)
}
