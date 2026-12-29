//! Device notification policy. Planning and delivery resolve the same local
//! interval. The master switch affects system delivery only.
use super::Home;
use api::views::QuietHours;
use std::io;
use world::{clock, params::QuietHours as Interval};

const HOURS: &str = "quiet_hours";
const NOTIFICATIONS: &str = "notifications";

fn resolve(file: &mut toml::Table, default: &Interval) -> io::Result<QuietHours> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid quiet_hours");
    let hours = match file.remove(HOURS) {
        Some(value) => value.try_into().map_err(|_| invalid())?,
        None => QuietHours {
            enabled: true,
            from: default.from.clone(),
            to: default.to.clone(),
        },
    };
    Home::normalize_hours(hours).ok_or_else(invalid)
}

fn interval(hours: QuietHours) -> Interval {
    // Equal bounds mean an empty interval. Keep the original end in settings.
    Interval {
        to: if hours.enabled {
            hours.to
        } else {
            hours.from.clone()
        },
        from: hours.from,
    }
}

impl Home {
    pub fn normalize_hours(hours: QuietHours) -> Option<QuietHours> {
        Some(QuietHours {
            enabled: hours.enabled,
            from: clock::normalize_hhmm(&hours.from)?,
            to: clock::normalize_hhmm(&hours.to)?,
        })
    }

    pub fn quiet_hours(&self, default: &Interval) -> io::Result<QuietHours> {
        resolve(&mut config_file::read(self.root())?, default)
    }

    pub fn set_quiet_hours(&self, hours: QuietHours) -> io::Result<QuietHours> {
        let hours = Self::normalize_hours(hours)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, HOURS))?;
        config_file::update_group(self.root(), HOURS, &hours)?;
        Ok(hours)
    }

    pub fn schedule(&self, default: &Interval) -> io::Result<Interval> {
        self.quiet_hours(default).map(interval)
    }

    /// Read one coherent settings snapshot, even during a concurrent edit.
    pub fn allows_notification(&self, default: &Interval, now: clock::Now) -> io::Result<bool> {
        let mut file = config_file::read(self.root())?;
        if file
            .get(NOTIFICATIONS)
            .is_some_and(|v| v.as_bool() != Some(true))
        {
            return Ok(false);
        }
        let hours = resolve(&mut file, default)?;
        Ok(!clock::in_quiet_hours(&interval(hours), now))
    }

    /// Upgrade only the local startup selection. Never adopt preferences
    /// during a switch. The current settings file always takes precedence.
    pub fn adopt_local_schedule(&self, world: &world::World, default: &Interval) -> io::Result<()> {
        let off = !world::settings::legacy_notifications(world).unwrap_or(true);
        let range = world::settings::legacy_quiet_hours(world)
            .ok()
            .flatten()
            .and_then(|old| {
                let hours = old.as_ref().unwrap_or(default);
                Self::normalize_hours(QuietHours {
                    enabled: old.is_some(),
                    from: hours.from.clone(),
                    to: hours.to.clone(),
                })
            });
        if !off && range.is_none() {
            return Ok(());
        }
        let mut edit = config_file::Edit::open(self.root())?;
        let adopt_switch = off && !edit.contains_key(NOTIFICATIONS);
        let range = range.filter(|_| !edit.contains_key(HOURS));
        if !adopt_switch && range.is_none() {
            return Ok(());
        }
        if adopt_switch {
            edit.put(NOTIFICATIONS, &false)?;
        }
        if let Some(hours) = range {
            edit.put(HOURS, &hours)?;
        }
        edit.commit()
    }
}
