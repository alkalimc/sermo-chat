//! Stable identifiers and ordering for the two renderers. Add a page once,
//! then handle its action exhaustively in both clients. No platform imports.
use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    Account,
    Quiet,
    Privacy,
    Chats,
    Endpoints,
    Quota,
    Saves,
    Corpus,
    Plugins,
    Advanced,
    Language,
    About,
}

use Page::*;
pub const SETTINGS: &[&[Page]] = &[
    &[Account, Quiet, Privacy, Chats],
    &[Endpoints, Quota, Saves, Corpus, Plugins],
    &[Advanced, Language, About],
];

/// Minutes since the last local interaction. Zero is a separate, explicit opt-out.
pub const INTERVALS: &[u32] = &[1, 5, 60, 300];
pub const CUSTOM_MINUTES: u32 = 600;
pub const MAX_MINUTES: u32 = 24 * 60 - 1;

/// Unambiguous elapsed time, never parsed as a date or local wall clock.
pub fn parse_duration(value: &str) -> Option<u32> {
    let (h, m) = value.split_once(':')?;
    if ![h, m]
        .iter()
        .all(|s| (1..=2).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let minutes = m.parse::<u32>().ok()?;
    let total = h.parse::<u32>().ok()? * 60 + minutes;
    (minutes < 60 && (1..=MAX_MINUTES).contains(&total)).then_some(total)
}
