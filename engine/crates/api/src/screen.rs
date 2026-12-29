//! Wire types for an already-open save. A missing capability is never offered.
use serde::{Deserialize, Serialize};

#[derive(Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuardRequest {
    Status,
    Activity,
    Lock,
    Unlock { password: String },
    Idle { minutes: u32 },
    TouchId { enabled: bool },
    Biometric,
}

impl Drop for GuardRequest {
    fn drop(&mut self) {
        if let Self::Unlock { password } = self {
            zeroize::Zeroize::zeroize(password);
        }
    }
}

#[derive(Clone, PartialEq, Serialize, specta::Type)]
pub struct GuardState {
    pub enabled: bool,
    pub locked: bool,
    pub minutes: u32,
    pub save: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touch_id: Option<bool>,
}
