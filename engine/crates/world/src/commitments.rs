//! One-shot follow-ups use the existing save's plan facts and delivery seeds.
//! Tools only prepare changes. The caller applies them inside the transaction
//! that completes the reply. Links are internal metadata, never model input.
use crate::{
    Actor, ChannelId, Connection, Error, FactId, FactKind, MessageId, Outcome, PersonId, Result,
    bond, channel,
    fact::{self, Fact, NewFact, Written},
    message,
};
use serde_json::{Value, json};

pub const MAX_PENDING: usize = 20;

#[derive(Debug)]
pub enum Change {
    Set {
        previous: Option<Fact>,
        plan: NewFact,
    },
    End {
        previous: Fact,
        outcome: Outcome,
    },
}

impl Change {
    pub fn previous(&self) -> Option<&Fact> {
        match self {
            Self::Set { previous, .. } => previous.as_ref(),
            Self::End { previous, .. } => Some(previous),
        }
    }
}

pub fn owned(db: &Connection, ch: ChannelId, person: &PersonId) -> Result<Vec<Fact>> {
    let author = Actor::Person(person.clone());
    let room = channel::get(db, ch)?;
    if !room.is_open() || !room.has(&author) || bond::is_disabled(db, person)? {
        return Err(Error::Invalid("follow-up unavailable here".into()));
    }
    fact::authored_plans(db, &author, ch, room.person())
}

/// The id in a saved copy must never grant control over the source.
pub fn links(m: &message::Message) -> Vec<FactId> {
    if m.author == Actor::User {
        return vec![];
    }
    m.attachment
        .as_ref()
        .and_then(|v| v.pointer("/commitments/created"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_i64().map(FactId))
        .collect()
}

/// Called only while committing the visible reply, after all model calls.
/// Recheck the exact question and any edited plan against concurrent clients.
pub fn commit(
    db: &Connection,
    source: &message::Message,
    speaker: &Actor,
    changes: &[Change],
    replacing: &[FactId],
    meta: &mut Option<Value>,
    now: i64,
) -> Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    if message::get(db, source.id)? != *source || source.author != Actor::User {
        return Err(Error::Invalid("the triggering message changed".into()));
    }
    let mut created = Vec::new();
    for change in changes {
        let person = speaker.person();
        let active = person.map(|p| owned(db, source.channel, p)).transpose()?;
        if let Some(old) = change.previous() {
            if !active.as_ref().is_some_and(|rows| rows.contains(old)) {
                return Err(Error::Invalid("the commitment changed".into()));
            }
            let outcome = match change {
                Change::End { outcome, .. } => *outcome,
                Change::Set { .. } => Outcome::Dropped,
            };
            fact::settle(db, old.id, outcome)?;
        }
        if let Change::Set { plan, previous } = change {
            let count = match active {
                Some(rows) => {
                    if plan.author != *speaker
                        || plan.audience != fact::Audience::Participants(source.channel)
                    {
                        return Err(Error::Invalid("wrong follow-up audience".into()));
                    }
                    rows.len().saturating_sub(usize::from(previous.is_some()))
                }
                None if *speaker == Actor::Host => {
                    if let Some(fact::Subject::Person(p)) = &plan.subject {
                        bond::ensure_available(db, p)?;
                    }
                    fact::pending_promises(db)?
                }
                _ => return Err(Error::Invalid("wrong follow-up speaker".into())),
            };
            if count >= MAX_PENDING || plan.kind != FactKind::Plan {
                return Err(Error::Invalid("too many commitments".into()));
            }
            let id = match fact::write(db, plan, now)? {
                Written::New(id) => id,
                Written::Duplicate { existing, .. } if fact::is_open(&fact::get(db, existing)?) => {
                    // A repeated request cannot take control of another
                    // message's reminder. Only its own regeneration may.
                    if !replacing.contains(&existing) {
                        continue;
                    }
                    existing
                }
                _ => return Err(Error::Invalid("commitment already closed".into())),
            };
            created.push(id.0);
        }
    }
    if !created.is_empty() {
        meta.get_or_insert_with(|| json!({}))["commitments"] =
            json!({"question":source.id.0,"created":created});
    }
    Ok(())
}

/// Removing a source never reopens a completed, cancelled or expired plan.
pub fn retire(db: &Connection, ids: &[FactId]) -> Result<()> {
    for id in ids {
        match fact::get(db, *id) {
            Ok(f) if fact::is_open(&f) && !f.delivered => {
                // An undone source is not an explicit cancellation. Remove its
                // unfulfilled effect so resending the same question can set it again.
                fact::retract(db, *id)?;
                fact::erase(db, &f)?;
                crate::settings::unset(db, &key(*id))?;
            }
            Ok(_) | Err(Error::NotFound { .. }) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn remove_source(db: &Connection, m: &message::Message, tail: bool) -> Result<()> {
    if channel::get(db, m.channel)?.is_favorites() {
        return Ok(());
    }
    if m.author != Actor::User {
        return retire(db, &links(m));
    }
    let mut stmt = db.prepare(
        "SELECT id FROM message WHERE channel=?1 AND id>?2 AND attachment IS NOT NULL
        AND json_type(attachment,'$.commitments.created')='array'
        AND (?3 OR json_extract(attachment,'$.commitments.question')=?2)",
    )?;
    for row in stmt.query_map((m.channel, m.id, tail), |r| r.get::<_, MessageId>(0))? {
        retire(db, &links(&message::get(db, row?)?))?;
    }
    Ok(())
}

/// A disabled speaker or a former group member cannot hand their work to
/// someone else. Keep history while terminating only outstanding work.
pub fn depart(db: &Connection, who: Option<&PersonId>, room: Option<ChannelId>) -> Result<()> {
    let subject = who.map(|p| format!("person:{}", p.0));
    db.execute(
        "UPDATE fact SET delivered=1,outcome='lapsed'
        WHERE kind='plan' AND outcome IS NULL AND delivered=0
        AND (?1 IS NULL OR author=?1 OR subject=?2)
        AND (?3 IS NULL OR (audience_kind='participants' AND audience_ref=?3))",
        (who, subject, room.map(|ch| ch.0.to_string())),
    )?;
    Ok(())
}

/// A short, save-local lease serializes desktop and terminal workers
/// without keeping a SQLite transaction alive across a network request.
/// A crashed worker cannot leave the plan permanently marked as sent.
#[derive(Debug, Clone)]
pub struct Claim {
    pub fact: Fact,
    expires: i64,
}

fn key(id: FactId) -> String {
    format!("commitment.claim.{}", id.0)
}

pub fn leased(db: &Connection, id: FactId, now: i64) -> Result<bool> {
    Ok(crate::settings::get::<i64>(db, &key(id))?.is_some_and(|until| until > now))
}

impl Claim {
    pub fn acquire(db: &Connection, id: FactId, now: i64) -> Result<Option<Self>> {
        crate::atomic(db, |db| {
            let fact = match fact::get(db, id) {
                Ok(fact) => fact,
                Err(Error::NotFound { .. }) => return Ok(None),
                Err(e) => return Err(e),
            };
            if !fact::is_open(&fact)
                || fact.delivered
                || fact.due.is_none_or(|d| d > now)
                || leased(db, id, now)?
                || crate::away::is_away(db)?
            {
                return Ok(None);
            }
            let expires = now.saturating_add(10 * crate::clock::MINUTE_MS);
            db.execute(
                "DELETE FROM settings WHERE key GLOB 'commitment.claim.[0-9]*'
                        AND json_type(value)='integer' AND CAST(value AS INTEGER)<=?1",
                [now],
            )?;
            crate::settings::set(db, &key(id), &expires)?;
            Ok(Some(Self { fact, expires }))
        })
    }

    fn owns(&self, db: &Connection) -> Result<bool> {
        Ok(crate::settings::get::<i64>(db, &key(self.fact.id))? == Some(self.expires))
    }
    pub fn valid(&self, db: &Connection) -> Result<bool> {
        if !self.owns(db)? || crate::away::is_away(db)? {
            return Ok(false);
        }
        match fact::get(db, self.fact.id) {
            Ok(f) => Ok(f == self.fact),
            Err(Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A transient failure backs off; the ordinary overdue policy still
    /// bounds the lifetime. Stale workers must not clear a successor's lease.
    pub fn release(&self, db: &Connection, retry: Option<i64>) -> Result<()> {
        crate::atomic(db, |db| {
            if self.owns(db)? {
                if let Some(at) = retry
                    && self.valid(db)?
                {
                    return crate::settings::set(db, &key(self.fact.id), &at);
                }
                crate::settings::unset(db, &key(self.fact.id))?;
            }
            Ok(())
        })
    }

    pub fn finish_host(&self, db: &Connection, outcome: Outcome) -> Result<bool> {
        crate::atomic(db, |db| {
            if self.fact.author != Actor::Host || !self.valid(db)? {
                return Ok(false);
            }
            fact::close(db, self.fact.id, outcome)?;
            self.release(db, None)?;
            Ok(true)
        })
    }
}
