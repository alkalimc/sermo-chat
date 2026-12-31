//! Resolve optional world details against the model catalog exactly once.
//! Each interpolation handles a single field. Inserted text is never used
//! as a template for another world field.
use super::{Names, Wording};
use std::borrow::Cow;

const INTRO: &[&str] = &["host.intro.app", "host.intro.terminal"];
const NOTICES: &[&str] = &[
    "host.quota_exhausted",
    "host.rate_limited",
    "host.reminder_failed",
    "host.reminder_done",
    "host.away_back",
];

impl Wording {
    /// Before synthesis, the adapter brief supplies the assistant's identity.
    /// A selected persona replaces that brief. Policy always comes from the client.
    pub fn for_session(corpus: &super::Words, layers: &crate::persona::HostLayers) -> Self {
        let mut words = Self::new(corpus);
        if layers.in_world.trim().is_empty()
            && let Some(manner) = words.entries.get("host.manner")
        {
            let value = format!("{}\n{manner}", words.get("harness.host.manner"));
            words.entries.insert("harness.host.manner".into(), value);
        }
        words
    }

    /// A nickname alone preserves the pack's role. A new name and
    /// biography together can describe a different identity.
    pub(crate) fn uses_default_role(&self, names: &Names) -> bool {
        names.about().is_none()
            || api::vocabulary::player_label(&self.entries, names.player()) == Some(names.user())
    }

    // Existing packs can include the former title anywhere in their
    // greeting or fallback brief. Choose neutral client wording for these
    // complete templates rather than editing the pack's prose or quotations.
    pub(super) fn template<'a>(&'a self, key: &'a str, names: &Names) -> Cow<'a, str> {
        if !self.uses_default_role(names) {
            if INTRO.contains(&key) {
                return self
                    .builtin(key)
                    .replace("{greeting}", self.builtin("host.greeting"))
                    .into();
            }
            if NOTICES.contains(&key) || matches!(key, "harness.host.manner" | "host.greeting") {
                return self.builtin(key).into();
            }
        }
        self.get(key).into()
    }

    pub(super) fn compose(&mut self) {
        for &key in INTRO {
            let intro = self
                .get(key)
                .replace("{greeting}", self.get("host.greeting"));
            self.entries.insert(key.into(), intro);
        }
        if let Some(address) = self.entries.get("host.address") {
            let (before, after) = self
                .get("host.addressed")
                .split_once("{text}")
                .expect("address template");
            let before = before.replace("{address}", address);
            let after = after.replace("{address}", address);
            for &key in NOTICES {
                self.entries
                    .insert(key.into(), format!("{before}{}{after}", self.get(key)));
            }
        }
        if let Some(noun) = self.entries.get("person.noun") {
            let extra = self
                .get("harness.collective.person")
                .replace("{person}", noun);
            let words = format!("{} {extra}", self.get("harness.collective"));
            self.entries.insert("harness.collective".into(), words);
        }
        if let Some(place) = self.entries.get("world.meeting") {
            let visit = self
                .get("harness.opening.visit_place")
                .replace("{place}", place);
            self.entries.insert("harness.opening.visit".into(), visit);
        }
    }
}
