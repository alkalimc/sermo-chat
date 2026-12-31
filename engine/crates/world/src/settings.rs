//! User settings: key -> JSON value. A missing key means the default.

use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::params::QuietHours;
use crate::types::{MonthDay, Tier};
use crate::{Error, Result};

pub const USER_ALIASES: &str = "user.previous_names";
pub const MUTED: &str = "channels.muted";
pub const PINNED: &str = "channels.pinned";
pub const USER_NAME: &str = "user.name";
pub const USER_BIRTHDAY: &str = "user.birthday";
pub const PLAYER_IDENTITY: &str = "user.identity";
pub const USER_BIO: &str = "user.bio";
/// The user has been through the first-run questions on this save (answered or skipped).
pub const USER_INTRODUCED: &str = "user.introduced";
/// At least a short role, ignoring punctuation and whitespace.
pub const BIO_MIN: usize = 4;
/// Longest personal bio, in characters.
pub const BIO_MAX: usize = 200;
pub const INTENSITY: &str = "intensity";
const QUIET_HOURS: &str = "quiet_hours";
/// Read only when adopting the previous local installation’s opt-out.
const NOTIFICATIONS: &str = "notifications";

/// Only profile data travels with the world.
pub struct Preferences {
    pub user_name: Option<String>,
    pub player_identity: Option<String>,
    pub birthday: Option<MonthDay>,
    pub bio: Option<String>,
}

/// Distinguish leaving an existing picture alone from explicitly restoring the default.
pub enum AvatarChange<'a> {
    Keep,
    Replace(Option<(&'a str, &'a [u8])>),
}

impl Preferences {
    pub fn read(conn: &Connection) -> Result<Self> {
        crate::snapshot(conn, |db| {
            Ok(Self {
                user_name: user_name(db)?,
                player_identity: player_identity(db)?,
                birthday: user_birthday(db)?,
                bio: user_bio(db)?,
            })
        })
    }

    /// Return whether the prompt prefix changed, only after a successful commit.
    pub fn save(&self, conn: &Connection) -> Result<bool> {
        self.save_with_avatar(conn, AvatarChange::Keep)
    }

    pub fn save_with_avatar(&self, conn: &Connection, avatar: AvatarChange<'_>) -> Result<bool> {
        self.save_profile(conn, avatar, None)
    }

    /// The former default address is supplied by the caller's corpus.
    /// Remember it in the same transaction as a rename, so old summaries
    /// can still identify the user after reopening a save.
    pub fn save_profile(
        &self,
        conn: &Connection,
        avatar: AvatarChange<'_>,
        default: Option<&str>,
    ) -> Result<bool> {
        crate::atomic(conn, |db| {
            let renamed = rename(db, self.user_name.as_deref(), default)?;
            let rebio = set_user_bio(db, self.bio.as_deref())?;
            let switched = player_identity(db)? != self.player_identity;
            if switched {
                match &self.player_identity {
                    Some(id) => set(db, PLAYER_IDENTITY, id)?,
                    None => unset(db, PLAYER_IDENTITY)?,
                }
            }
            match &self.birthday {
                Some(d) => set(db, USER_BIRTHDAY, d)?,
                None => unset(db, USER_BIRTHDAY)?,
            }
            set(db, USER_INTRODUCED, &true)?;
            if let AvatarChange::Replace(image) = avatar {
                set_user_avatar(db, image)?;
            }
            // A different identity can change the name even with the same custom bio.
            Ok(renamed || rebio || switched)
        })
    }
}

/// Whether this build reads `key`. Unknown keys remain opaque on open and migration.
#[cfg(test)]
pub(crate) fn is_known(key: &str) -> bool {
    crate::plugin_state::reserved(key)
        || key.starts_with("scene.")
        || key.starts_with("commitment.claim.")
        || [
            USER_NAME,
            USER_ALIASES,
            PINNED,
            MUTED,
            USER_BIRTHDAY,
            USER_BIO,
            PLAYER_IDENTITY,
            USER_INTRODUCED,
            INTENSITY,
            QUIET_HOURS,
            NOTIFICATIONS,
            crate::away::AWAY,
            crate::away::SPENT,
            crate::presence::ANNOUNCED,
            crate::presence::BIRTHDAY_SAID,
        ]
        .contains(&key)
}

/// The stored value, `None` when the key is absent.
pub fn get<T: DeserializeOwned>(conn: &Connection, key: &str) -> Result<Option<T>> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?;
    raw.map(|s| serde_json::from_str(&s).map_err(Error::from))
        .transpose()
}

pub fn set<T: Serialize + ?Sized>(conn: &Connection, key: &str, value: &T) -> Result<()> {
    if matches!(key, QUIET_HOURS | NOTIFICATIONS) {
        return Err(Error::Invalid("device setting in save".into()));
    }
    conn.execute(
        "INSERT INTO settings(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, serde_json::to_string(value)?),
    )?;
    Ok(())
}

/// Back to the default.
pub fn unset(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    Ok(())
}

pub fn user_name(conn: &Connection) -> Result<Option<String>> {
    Ok(get::<Option<String>>(conn, USER_NAME)?.flatten())
}

/// Set (or with `None` / blank, clear) the user's name. Returns whether it changed: a
/// rename means every channel must roll over its segment, since sent bytes are never
/// rewritten and the name reaches the model only through new ones.
pub fn set_user_name(conn: &Connection, name: Option<&str>) -> Result<bool> {
    crate::atomic(conn, |db| rename(db, name, None))
}

fn rename(db: &Connection, name: Option<&str>, default: Option<&str>) -> Result<bool> {
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    let default = default.map(str::trim).filter(|n| !n.is_empty());
    let old = user_name(db)?;
    if old.as_deref() == name {
        return Ok(false);
    }
    let mut previous = previous_names(db)?;
    // First-run setup is not a change of identity. A default title
    // can have been used only after a conversation has actually begun.
    let old = match old {
        None if default.is_some() && crate::message::last_user_message_at(db)?.is_some() => {
            default.map(str::to_owned)
        }
        name => name,
    };
    previous.retain(|n| Some(n.as_str()) != name.or(default) && Some(n) != old.as_ref());
    if let Some(old) = old.filter(|n| Some(n.as_str()) != name.or(default)) {
        previous.insert(0, old);
    }
    set(db, USER_ALIASES, &previous)?;
    match name {
        Some(n) => set(db, USER_NAME, n)?,
        None => unset(db, USER_NAME)?,
    }
    Ok(true)
}

/// Resolve a name change without rewriting quotations, messages or other people's names.
pub fn previous_names(conn: &Connection) -> Result<Vec<String>> {
    Ok(get(conn, USER_ALIASES)?.unwrap_or_default())
}

pub fn player_identity(conn: &Connection) -> Result<Option<String>> {
    get(conn, PLAYER_IDENTITY)
}

pub fn valid_bio(text: &str) -> bool {
    let text = text.trim();
    text.chars().take(BIO_MAX + 1).count() <= BIO_MAX
        && text
            .chars()
            .filter(|c| c.is_alphanumeric())
            .take(BIO_MIN)
            .count()
            == BIO_MIN
}

pub fn user_bio(conn: &Connection) -> Result<Option<String>> {
    // Older, shorter bios remain on disk until the next profile edit.
    Ok(get::<Option<String>>(conn, USER_BIO)?
        .flatten()
        .filter(|text| valid_bio(text)))
}

/// Set (or with `None` / blank, clear) the personal bio. Returns whether it changed, which
/// like a rename means the channels' logs must roll over: it sits in the cached prefix.
pub fn set_user_bio(conn: &Connection, bio: Option<&str>) -> Result<bool> {
    let bio = bio.map(str::trim).filter(|b| !b.is_empty());
    if bio.is_some_and(|b| !valid_bio(b)) {
        return Err(Error::Invalid("invalid biography length".into()));
    }
    if get::<Option<String>>(conn, USER_BIO)?.flatten().as_deref() == bio {
        return Ok(false);
    }
    match bio {
        Some(b) => set(conn, USER_BIO, b)?,
        None => unset(conn, USER_BIO)?,
    }
    Ok(true)
}

/// The user's own picture: its MIME type and bytes. It lives in the save, so it is
/// encrypted with it and travels with an export.
pub fn user_avatar(conn: &Connection) -> Result<Option<(String, Vec<u8>)>> {
    Ok(conn
        .query_row("SELECT mime, data FROM user_avatar WHERE id = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?)
}

pub fn set_user_avatar(conn: &Connection, image: Option<(&str, &[u8])>) -> Result<()> {
    match image {
        Some((mime, data)) => conn.execute(
            "INSERT INTO user_avatar(id, mime, data) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET mime = excluded.mime, data = excluded.data",
            (mime, data),
        )?,
        None => conn.execute("DELETE FROM user_avatar", [])?,
    };
    Ok(())
}

pub fn user_birthday(conn: &Connection) -> Result<Option<MonthDay>> {
    Ok(get::<Option<MonthDay>>(conn, USER_BIRTHDAY)?.flatten())
}

pub fn intensity(conn: &Connection) -> Result<Tier> {
    // An old limited preference must never opt the user into unlimited usage.
    match get::<String>(conn, INTENSITY)?.as_deref() {
        None => Ok(Tier::default()),
        Some("extra_high" | "max") => Ok(Tier::High),
        Some(value) => Tier::parse(value).ok_or_else(|| Error::Invalid("unknown intensity".into())),
    }
}

/// Only run on the private, staged copy of an import or export.
pub fn strip_device_preferences(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM settings WHERE key IN (?1, ?2)",
        (QUIET_HOURS, NOTIFICATIONS),
    )?;
    Ok(())
}

/// Read-only migration input. Scheduling never consults these historical keys.
pub fn legacy_quiet_hours(conn: &Connection) -> Result<Option<Option<QuietHours>>> {
    get(conn, QUIET_HOURS)
}

pub fn legacy_notifications(conn: &Connection) -> Result<bool> {
    Ok(get(conn, NOTIFICATIONS)?.unwrap_or(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every key constant declared in this file is one `is_known` keeps.
    #[test]
    fn every_key_declared_here_is_known() {
        let src = include_str!("settings.rs");
        let mut seen = 0;
        for line in src.lines().filter(|l| l.starts_with("pub const ")) {
            if let Some((_, rest)) = line.split_once(": &str = \"") {
                let key = rest.trim_end_matches("\";");
                assert!(is_known(key), "{key}");
                seen += 1;
            }
        }
        assert!(seen >= 7, "{seen}");
        assert!(!is_known("voice.someone") && !is_known("voice") && !is_known("old.thing"));
    }
    use crate::testing::*;

    #[test]
    fn previous_names_follow_the_save_and_do_not_include_the_current_name() {
        let w = world();
        for n in ["A", "B", "C", "B"] {
            set_user_name(&w, Some(n)).unwrap();
        }
        assert_eq!(previous_names(&w).unwrap(), ["C", "A"]);
        set_user_name(&w, None).unwrap();
        assert_eq!(previous_names(&w).unwrap(), ["B", "C", "A"]);
    }

    #[test]
    fn defaults_and_round_trips() {
        let w = world();
        assert_eq!(user_name(&w).unwrap(), None);
        assert_eq!(intensity(&w).unwrap(), Tier::Middle);
        assert!(legacy_notifications(&w).unwrap());
        assert_eq!(legacy_quiet_hours(&w).unwrap(), None);
        set(&w, USER_NAME, "someone").unwrap();
        set(&w, USER_BIRTHDAY, "02-29").unwrap();
        for old in ["extra_high", "max"] {
            set(&w, INTENSITY, &old).unwrap();
            assert_eq!(intensity(&w).unwrap(), Tier::High);
            assert_eq!(get::<String>(&w, INTENSITY).unwrap().as_deref(), Some(old));
        }
        set(&w, INTENSITY, &Tier::Ultra).unwrap();
        assert!(set(&w, QUIET_HOURS, &None::<QuietHours>).is_err());
        assert!(set(&w, NOTIFICATIONS, &false).is_err());
        w.execute_batch("INSERT INTO settings(key,value) VALUES ('quiet_hours','null'),('notifications','false')").unwrap();
        assert_eq!(user_name(&w).unwrap().as_deref(), Some("someone"));
        assert_eq!(
            user_birthday(&w).unwrap(),
            Some(MonthDay { month: 2, day: 29 })
        );
        assert_eq!(intensity(&w).unwrap(), Tier::Ultra);
        assert_eq!(legacy_quiet_hours(&w).unwrap(), Some(None));
        assert!(!legacy_notifications(&w).unwrap());

        assert!(!set_user_name(&w, Some(" someone ")).unwrap(), "same name");
        assert!(set_user_name(&w, Some("other")).unwrap());
        assert!(set_user_name(&w, Some("  ")).unwrap());
        assert_eq!(user_name(&w).unwrap(), None);
        assert!(!set_user_name(&w, None).unwrap());

        unset(&w, QUIET_HOURS).unwrap();
        assert!(legacy_quiet_hours(&w).unwrap().is_none());
        set(&w, USER_BIRTHDAY, "13-40").unwrap();
        assert!(user_birthday(&w).is_err());
    }

    #[test]
    fn bio_trims_bounds_and_reports_change() {
        let w = world();
        assert_eq!(user_bio(&w).unwrap(), None);
        assert!(set_user_bio(&w, Some("  likes tea ")).unwrap());
        assert_eq!(user_bio(&w).unwrap().as_deref(), Some("likes tea"));
        assert!(!set_user_bio(&w, Some("likes tea")).unwrap());
        let mut profile = Preferences::read(&w).unwrap();
        for id in ["sea", "sky"] {
            profile.player_identity = Some(id.into());
            assert!(profile.save(&w).unwrap());
            assert!(!profile.save(&w).unwrap());
            assert_eq!(user_bio(&w).unwrap().as_deref(), Some("likes tea"));
        }
        assert!(!valid_bio("... 空  白 。"));
        assert!(valid_bio("见习医师"));
        assert!(set_user_bio(&w, Some("短")).is_err());
        let long = "x".repeat(BIO_MAX + 1);
        assert!(set_user_bio(&w, Some(&long)).is_err());
        assert!(
            set_user_bio(&w, Some(&"é".repeat(BIO_MAX))).is_ok(),
            "characters, not bytes"
        );
        assert!(set_user_bio(&w, Some(" ")).unwrap());
        assert_eq!(user_bio(&w).unwrap(), None);
        assert!(!set_user_bio(&w, None).unwrap());
    }

    #[test]
    fn avatar_blob_round_trips_and_clears() {
        let w = world();
        assert_eq!(user_avatar(&w).unwrap(), None);
        set_user_avatar(&w, Some(("image/png", &[0, 1, 2, 255]))).unwrap();
        set_user_avatar(&w, Some(("image/jpeg", &[9, 8]))).unwrap();
        assert_eq!(
            user_avatar(&w).unwrap(),
            Some(("image/jpeg".to_owned(), vec![9, 8]))
        );
        set_user_avatar(&w, None).unwrap();
        assert_eq!(user_avatar(&w).unwrap(), None);
    }
}
