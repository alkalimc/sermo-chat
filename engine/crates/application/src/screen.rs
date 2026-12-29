//! Per-client lock for the open save. The two clients use the same deadlines,
//! retry rules, settings file and selection checks, but have independent sessions.
use api::screen::{GuardRequest, GuardState};
use save_store::home::Home;
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime},
};

pub struct Verification(String, bool);

#[derive(Clone, Copy, PartialEq)]
pub enum Selection {
    Keep,
    Refresh,
    Retry,
    Committed,
}

pub struct ScreenGuard {
    sensor: fn() -> bool,
    home: Home,
    target: Option<(String, String)>,
    minutes: u32,
    locked: bool,
    pending_commit: bool,
    touch_id: Option<bool>,
    last: Instant,
    wall: SystemTime,
    failures: u32,
    retry_at: Instant,
}
impl ScreenGuard {
    pub fn load(root: &Path) -> Self {
        Self::with_sensor(root, || false)
    }

    pub fn with_sensor(root: &Path, sensor: fn() -> bool) -> Self {
        let home = Home::new(root);
        let minutes = home
            .auto_lock_minutes()
            .filter(|&n| valid_interval(n))
            .unwrap_or(15);
        Self {
            sensor,
            home,
            minutes,
            target: None,
            locked: false,
            pending_commit: false,
            touch_id: None,
            last: Instant::now(),
            wall: SystemTime::now(),
            failures: 0,
            retry_at: Instant::now(),
        }
    }
    pub fn root(&self) -> &Path {
        self.home.root()
    }
    pub fn pending_commit(&self) -> bool {
        self.pending_commit
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    pub fn status(&self) -> GuardState {
        GuardState {
            enabled: self.target.is_some(),
            locked: self.locked,
            minutes: self.minutes,
            touch_id: self.touch_id,
            save: self
                .target
                .as_ref()
                .filter(|_| self.locked)
                .map(|t| t.1.clone()),
        }
    }
    fn select(&mut self, target: Option<(String, String)>) {
        if self.target != target {
            // Preserve an idle/manual lock across a committed switch to
            // another encrypted selection. Only its new key may unlock it.
            self.locked &= target.is_some();
            self.target = target;
            self.touch_id = self
                .target
                .as_ref()
                .and_then(|_| (self.sensor)().then_some(false));
            self.failures = 0;
            self.retry_at = Instant::now();
            self.touch();
        }
    }
    pub fn reconcile(&mut self, sync: Selection, selected: Option<Option<(String, String)>>) {
        // Another switch may hold the engine lease just after a commit.
        // Keep its authority to rebind a locked session until we get a definite answer.
        self.pending_commit |= sync == Selection::Committed;
        if let Some(target) = selected {
            if !self.locked || self.pending_commit {
                self.select(target);
            }
            self.pending_commit = false;
        }
    }
    fn touch(&mut self) {
        self.last = Instant::now();
        self.wall = SystemTime::now();
    }
    fn expire(&mut self) {
        if self.remaining().is_some_and(|time| time.is_zero()) {
            self.locked = true;
        }
    }

    /// Poll only protected sessions. Wall time catches up after suspend.
    pub fn remaining(&self) -> Option<Duration> {
        if self.target.is_none() || self.minutes == 0 {
            return None;
        }
        let elapsed = self
            .last
            .elapsed()
            .max(self.wall.elapsed().unwrap_or_default());
        Some(Duration::from_secs(u64::from(self.minutes) * 60).saturating_sub(elapsed))
    }

    /// Snapshot before running a blocking verifier. run() rechecks this generation.
    pub fn challenge(&self, request: &GuardRequest) -> Result<String, String> {
        match request {
            GuardRequest::Unlock { .. } if !self.locked => return Err("locked".into()),
            GuardRequest::Unlock { .. } if Instant::now() < self.retry_at => {
                return Err("wait".into());
            }
            GuardRequest::Unlock { .. } => (),
            GuardRequest::Biometric if self.locked && self.touch_id == Some(true) => (),
            GuardRequest::TouchId { enabled: true } if !self.locked && self.touch_id.is_some() => {}
            _ => return Err("denied".into()),
        }
        Ok(self.target.as_ref().ok_or("locked")?.0.clone())
    }

    pub fn verify(
        engine: &crate::Engine,
        request: &GuardRequest,
        generation: String,
        authenticate: fn() -> bool,
    ) -> Result<Verification, String> {
        let ok = match request {
            GuardRequest::Unlock { password } => match engine.verify_session(&generation, password)
            {
                Ok(()) => true,
                Err(api::ApiError::WrongPassword) => false,
                Err(_) => return Err("io".into()),
            },
            GuardRequest::Biometric | GuardRequest::TouchId { enabled: true } if authenticate() => {
                if engine
                    .protected_session()
                    .map_err(|_| "io")?
                    .is_none_or(|(id, _)| id != generation)
                {
                    return Err("locked".into());
                }
                true
            }
            _ => return Err("denied".into()),
        };
        Ok(Verification(generation, ok))
    }

    pub fn run(
        &mut self,
        request: GuardRequest,
        verified: Option<Verification>,
    ) -> Result<(), String> {
        self.expire();
        match request {
            GuardRequest::Status => (),
            GuardRequest::Activity if !self.locked => self.touch(),
            GuardRequest::Activity => (),
            GuardRequest::Lock => self.locked = self.target.is_some(),
            GuardRequest::TouchId { enabled } => {
                if self.locked || self.touch_id.is_none() || self.target.is_none() {
                    return Err("invalid".into());
                }
                if enabled
                    && !verified.is_some_and(|Verification(id, ok)| {
                        ok && self.target.as_ref().is_some_and(|t| t.0 == id)
                    })
                {
                    return Err("denied".into());
                }
                self.touch_id = Some(enabled);
            }
            GuardRequest::Biometric if self.touch_id != Some(true) => return Err("denied".into()),
            GuardRequest::Unlock { .. } | GuardRequest::Biometric => {
                let Verification(generation, ok) = verified.ok_or("locked")?;
                if !self.locked || self.target.as_ref().is_none_or(|t| t.0 != generation) {
                    return Err("locked".into());
                }
                if !ok {
                    self.failures = self.failures.saturating_add(1);
                    if self.failures >= 5 {
                        self.retry_at = Instant::now()
                            + Duration::from_secs(5u64 << (self.failures - 5).min(4));
                    }
                    return Err("wrong".into());
                }
                self.failures = 0;
                self.touch();
                self.locked = false;
            }
            GuardRequest::Idle { minutes } => {
                if self.locked || self.target.is_none() || !valid_interval(minutes) {
                    return Err("invalid".into());
                }
                if minutes != self.minutes {
                    self.home.set_auto_lock_minutes(minutes).map_err(|_| "io")?;
                }
                self.minutes = minutes;
                self.touch();
            }
        }
        Ok(())
    }
}

fn valid_interval(n: u32) -> bool {
    n <= api::interface::MAX_MINUTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use GuardRequest::*;
    use ScreenGuard as State;
    #[test]
    fn interval_and_sensor_capabilities_follow_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut s = State::with_sensor(root, || true);
        s.select(Some(("first".into(), "a".into())));
        for minutes in [1, 5, 15, 30, 60, 87, 300, 1439, 0] {
            s.run(Idle { minutes }, None).unwrap();
            assert_eq!(State::load(root).status().minutes, minutes);
        }
        for minutes in [1440, u32::MAX] {
            assert!(s.run(Idle { minutes }, None).is_err());
        }
        let allow = || TouchId { enabled: true };
        assert!(s.run(allow(), None).is_err());
        let verified = Some(Verification(s.challenge(&allow()).unwrap(), true));
        s.run(allow(), verified).unwrap();
        s.run(Lock, None).unwrap();
        let verified = Some(Verification(s.challenge(&Biometric).unwrap(), true));
        s.run(Biometric, verified).unwrap();
        s.select(Some(("second".into(), "b".into())));
        assert_eq!(s.status().touch_id, Some(false));
        assert!(s.challenge(&Biometric).is_err());
    }

    #[test]
    fn busy_after_commit_retries_even_without_frontend_activity() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = State::load(dir.path());
        s.reconcile(Selection::Committed, None);
        s.reconcile(Selection::Refresh, None);
        assert!(s.pending_commit);
        s.reconcile(Selection::Retry, Some(Some(("first".into(), "one".into()))));
        assert!(s.status().enabled && !s.pending_commit);
        s.run(Lock, None).unwrap();
        s.reconcile(Selection::Committed, None);
        s.reconcile(Selection::Retry, None);
        assert!(s.pending_commit && s.locked);
        s.reconcile(
            Selection::Retry,
            Some(Some(("second".into(), "two".into()))),
        );
        assert_eq!(s.status().save.as_deref(), Some("two"));
        assert!(!s.pending_commit);
        s.reconcile(Selection::Refresh, Some(None));
        assert!(s.locked);
        s.reconcile(Selection::Committed, Some(None));
        assert!(!s.locked && !s.status().enabled);
    }

    #[test]
    fn committed_selection_rebinds_an_in_flight_lock() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::load(dir.path());
        state.select(Some(("old".into(), "old save".into())));
        state.run(Lock, None).unwrap();
        state.select(Some(("new".into(), "new save".into())));
        assert!(state.status().locked);
        assert_eq!(state.status().save.as_deref(), Some("new save"));
        let unlock = || Unlock {
            password: String::new(),
        };
        assert!(
            state
                .run(unlock(), Some(Verification("old".into(), true)))
                .is_err()
        );
        state
            .run(unlock(), Some(Verification("new".into(), true)))
            .unwrap();
        state.run(Lock, None).unwrap();
        state.select(None);
        assert!(!state.status().locked && !state.status().enabled);
    }

    #[test]
    fn only_a_protected_session_locks_and_only_the_same_session_can_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = State::load(dir.path());
        s.run(Lock, None).unwrap();
        assert!(!s.status().locked && !s.status().enabled);
        s.select(Some(("session".into(), "sample".into())));
        s.run(Idle { minutes: 1 }, None).unwrap();
        let raw = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert_eq!(raw.trim(), "auto_lock_minutes = 1");
        s.wall -= Duration::from_secs(61);
        s.run(Activity, None).unwrap();
        assert!(s.status().locked);
        assert!(s.run(Idle { minutes: 0 }, None).is_err());
        let unlock = || Unlock {
            password: String::new(),
        };
        assert!(
            s.run(unlock(), Some(Verification("session".into(), false)))
                .is_err()
        );
        assert!(
            s.run(unlock(), Some(Verification("old".into(), true)))
                .is_err()
        );
        assert!(s.status().locked);
        s.run(unlock(), Some(Verification("session".into(), true)))
            .unwrap();
        assert!(!s.status().locked);
        s.run(Idle { minutes: 0 }, None).unwrap();
        s.wall -= Duration::from_secs(36000);
        s.run(Status, None).unwrap();
        assert!(!s.status().locked);
        s.select(None);
        assert!(!s.status().enabled);
    }
}
