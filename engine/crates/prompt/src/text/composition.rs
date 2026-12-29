//! Resolve optional world details against the model catalog exactly once.
//! Each interpolation handles a single field. Inserted text is never used
//! as a template for another world field.
use super::Wording;

impl Wording {
    pub(super) fn compose(&mut self) {
        if let Some(manner) = self.entries.get("host.manner") {
            let value = format!("{}\n{manner}", self.get("harness.host.manner"));
            self.entries.insert("harness.host.manner".into(), value);
        }
        for key in ["host.intro.app", "host.intro.terminal"] {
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
            for key in [
                "host.quota_exhausted",
                "host.rate_limited",
                "host.reminder_failed",
                "host.reminder_done",
                "host.away_back",
            ] {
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
