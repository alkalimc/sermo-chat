//! Taking one message out of a conversation, and writing a reply again.
//!
//! Deleting a message invalidates the entire channel cache. A clipped,
//! quoted or forwarded line cannot be safely removed by searching text.
//! Previously generated summaries and memories remain separate records.
//!
//! Regeneration reuses a live question or rebuilds it from durable records.
//! A failed or cancelled attempt restores the withdrawn reply and its links.

use std::ops::Deref;
use std::sync::Arc;

use api::events::{MessageAdded, MessageRemoved, WorldChange};
use world::log;
use world::{Actor, ChannelId, ChannelKind, MessageId, SegmentId, Shape, channel, message, seed};

use crate::agent::{Agent, Event};
use crate::assemble;
use crate::error::{Error, Result};
use crate::request;
use crate::session::Turn;
use crate::view;

/// A regeneration begun: the channel held, the old reply taken out, the new turn ready.
#[must_use = "dropping the regeneration restores the original reply"]
pub struct Regeneration(Pending<Arc<Agent>>);

/// An inline turn borrows its agent. A background turn keeps its original agent
/// alive, even if the task is cancelled before its first poll.
struct Pending<A: Deref<Target = Agent>> {
    agent: A,
    _guard: tokio::sync::OwnedMutexGuard<()>,
    _linked: Vec<tokio::sync::OwnedMutexGuard<()>>,
    taken: Option<Taken>,
    turn: Turn,
    question: Option<String>,
}

impl<A: Deref<Target = Agent>> Drop for Pending<A> {
    fn drop(&mut self) {
        // Tokio drops an aborted future without returning from drive(). Roll back
        // synchronously before releasing the channel to a queued turn or rewind.
        if let Some(taken) = self.taken.take()
            && self.agent.put_back(taken, &mut self.turn).is_err()
        {
            self.agent
                .diagnose(&self.turn, crate::diag::Event::RestoreFailed, None);
        }
    }
}

/// What a regeneration took out, to put back if the new reply fails.
struct Taken {
    reply: message::WithdrawnReply,
    entries: Vec<log::Entry>,
    seeds: Vec<i64>,
    segment: SegmentId,
    /// First slot after the live question. None for a newly built prefix
    /// which must be discarded as a whole on cancellation.
    from: Option<u32>,
    asked: Option<message::Message>,
}

impl Agent {
    /// An edit invalidates the log of every chat introduced by its offers.
    /// Never destroy a segment while that conversation is answering. The
    /// caller holds the source channel, so no new introductions can open.
    pub(crate) fn lock_introductions(
        &self,
        source: &message::Message,
        tail: bool,
    ) -> Result<Vec<tokio::sync::OwnedMutexGuard<()>>> {
        let linked = {
            let conn = self.db();
            let ids = message::action_sources(&conn, source, tail)?;
            message::introductions(&conn, source.channel, &ids)?
        };
        let mut seen = std::collections::HashSet::from([source.channel]);
        linked
            .into_iter()
            .filter(|(ch, _)| seen.insert(*ch))
            .map(|(ch, _)| self.try_lock_channel(ch).ok_or(Error::Busy))
            .collect()
    }

    /// Delete one message of `ch`, the user's or a person's or the host's. Refused while a
    /// turn is running in the channel. `MessageRemoved` follows.
    pub fn delete_message(&self, ch: ChannelId, id: MessageId) -> Result<()> {
        let _turn = self.try_lock_channel(ch).ok_or(Error::Busy)?;
        let m = message::get(&self.db(), id)?;
        let _linked = self.lock_introductions(&m, false)?;
        let affected = world::atomic(&self.db(), |conn| {
            if m.channel != ch || message::get(conn, id)? != m {
                return Err(world::Error::Invalid(
                    "the message is in another channel".into(),
                ));
            }
            Ok(message::remove_with_changes(conn, id)?.1)
        })?;
        self.emit(Event::MessageRemoved(MessageRemoved {
            channel: view::channel_id(ch),
            message: view::message_id(id),
        }));
        self.history_changed(affected);
        Ok(())
    }

    fn history_changed(&self, channels: Vec<ChannelId>) {
        let mut changes = vec![WorldChange::Digest];
        changes.extend(channels.into_iter().map(|id| WorldChange::Channel {
            id: view::channel_id(id),
        }));
        self.changed(changes);
    }

    /// Write the latest reply of a person or the host again, in place of the old one (a
    /// bad first line of an opening, say). Refused while a turn runs in the channel, for
    /// a message that is not the channel's latest, and for the user's own. The turn runs to
    /// its end here; events carry what it writes.
    pub async fn regenerate(&self, ch: ChannelId, id: MessageId) -> Result<()> {
        Pending::begin(self, ch, id)?.finish().await
    }

    /// The checks and the cut of [`Agent::regenerate`]: after this the old reply is out
    /// of the channel and the log, and the channel is held for the new one. Apart from
    /// `finish_regenerate` so a command can answer its refusals at once and run the rest in
    /// the background.
    pub fn begin_regenerate(
        self: &Arc<Self>,
        ch: ChannelId,
        id: MessageId,
    ) -> Result<Regeneration> {
        Pending::begin(self.clone(), ch, id).map(Regeneration)
    }

    /// The new reply of a regeneration begun; the old one comes back if there is none.
    pub async fn finish_regenerate(&self, started: Regeneration) -> Result<()> {
        if !std::ptr::eq(self, started.0.agent.as_ref()) {
            return Err(Error::Invalid(
                "regeneration belongs to another agent".into(),
            ));
        }
        started.0.finish().await
    }
}

impl<A: Deref<Target = Agent>> Pending<A> {
    fn begin(agent: A, ch: ChannelId, id: MessageId) -> Result<Self> {
        let guard = agent.try_lock_channel(ch).ok_or(Error::Busy)?;
        let (m, before, kind, seeds, host) = {
            let conn = agent.db();
            let m = message::get(&conn, id)?;
            let c = channel::get(&conn, ch)?;
            if m.channel != ch || c.is_favorites() {
                return Err(Error::Invalid("not a reply of this channel".into()));
            }
            if m.author == Actor::User
                || projection::meta::MessageMeta::of(m.attachment.as_ref()).service
                || message::last(&conn, ch)?.is_none_or(|l| l.id != id)
            {
                return Err(Error::NotRegenerable("regenerate_latest"));
            }
            // A one-reply visitor has left. Regenerating as a regular member
            // would give that visitor the owner's full conversation.
            if !c.has(&m.author) {
                return Err(Error::NotRegenerable("regenerate_latest"));
            }
            let mut before = message::history(&conn, ch, Some(id), 1)?.pop();
            // A lookup acknowledgement is part of the same exchange. It is
            // not an autonomous opening, nor the question to replay.
            if let Some(source) = m
                .attachment
                .as_ref()
                .and_then(|v| v.get("lookup_answer_for"))
                .and_then(|v| v.as_i64())
                && source < m.id.0
                && let Ok(user) = message::get(&conn, MessageId(source))
                && user.channel == m.channel
                && crate::flows::original_user(&user)
            {
                before = Some(user);
            } else if let Some(progress) = &before
                && progress.author == m.author
                && let Some(q) = progress
                    .attachment
                    .as_ref()
                    .and_then(|v| v.get("progress_for"))
                    .and_then(|v| v.as_i64())
                && let Some(user) = message::history(&conn, ch, Some(progress.id), 1)?.pop()
                && user.id.0 == q
                && crate::flows::original_user(&user)
            {
                before = Some(user);
            }
            let seeds = seed::for_message(&conn, id)?;
            let host = c.is_host_channel();
            (m, before, c.kind, seeds, host)
        };
        let linked = agent.lock_introductions(&m, false)?;
        // An opening carries the seed it was delivered for; its words answer no one.
        let group_source = (m.author == Actor::Host && !host)
            .then_some(m.attachment.as_ref())
            .flatten()
            .and_then(|v| v.get("group_source")?.as_i64())
            .filter(|id| *id < m.id.0)
            .map(MessageId);
        let answers = group_source.is_none()
            && seeds.is_empty()
            && before.as_ref().is_some_and(|b| b.author == Actor::User);
        let shape = match (m.author == Actor::Host, kind, answers) {
            (true, _, _) => Shape::Host,
            (_, ChannelKind::Group, true) => Shape::Group,
            (_, ChannelKind::Group, false) => Shape::Interject,
            (_, _, true) => Shape::Direct,
            (_, _, false) => Shape::Opening,
        };
        let mut turn = Turn::new(ch, m.author.clone(), shape);
        turn.replaying = true;
        if shape == Shape::Interject
            && let Some(peer) = m
                .attachment
                .as_ref()
                .and_then(|v| v.get("peer_listener")?.as_str())
        {
            let peer = world::PersonId::from(peer);
            if m.author.person() != Some(&peer)
                && channel::get(&agent.db(), ch)?.has(&Actor::Person(peer.clone()))
            {
                turn.peer_listener = Some(peer);
            }
        }
        turn.acknowledged = m
            .attachment
            .as_ref()
            .and_then(|v| v.get("lookup_answer_for"))
            .is_some();
        turn.replacing = world::commitments::links(&m);
        turn.authorized = shape == Shape::Host
            && answers
            && before.as_ref().is_some_and(crate::flows::original_user);
        let question = before
            .as_ref()
            .filter(|m| answers && crate::flows::original_user(m))
            .map(|m| m.text.clone());
        let asked = before.filter(|_| answers);
        turn.question = asked
            .as_ref()
            .filter(|m| crate::flows::original_user(m))
            .cloned();
        let (seg, from) = agent.replay_segment(ch, asked.as_ref().map_or(id, |m| m.id))?;
        let prepare = || -> Result<Taken> {
            if shape == Shape::Host && !host {
                let names = agent.segment_names(seg)?;
                turn.group_source = group_source;
                let from_user = turn.question.is_some()
                    || group_source.is_some_and(|id| {
                        message::get(&agent.db(), id).is_ok_and(|source| {
                            source.channel == ch && crate::flows::original_user(&source)
                        })
                    });
                turn.private_instructions =
                    Some(agent.host_group_instructions(ch, &names, from_user));
            }
            if turn.authorized {
                turn.note_source = question.clone();
            }
            if matches!(shape, Shape::Direct | Shape::Group | Shape::Interject) && seeds.is_empty()
            {
                let last_user = message::history(&agent.db(), ch, Some(id), 8)?
                    .into_iter()
                    .rev()
                    .find(|m| m.author == Actor::User);
                if let Some(user) = last_user {
                    agent.guide_reply(seg, &mut turn, &user)?;
                }
            }
            agent.take(&m, asked, seeds, seg, from)
        };
        let taken = match prepare() {
            Ok(taken) => taken,
            Err(e) => {
                if from.is_none() {
                    log::discard(&agent.db(), seg)?;
                }
                return Err(e);
            }
        };
        let pending = Self {
            agent,
            _guard: guard,
            _linked: linked,
            taken: Some(taken),
            turn,
            question,
        };
        pending.agent.emit(Event::MessageRemoved(MessageRemoved {
            channel: view::channel_id(ch),
            message: view::message_id(id),
        }));
        Ok(pending)
    }

    async fn finish(mut self) -> Result<()> {
        let agent = &self.agent;
        let taken = self.taken.as_ref().expect("pending reply");
        if taken.from.is_none() {
            // Pending::drop restores the reply even if building context fails.
            agent.replay_question(&mut self.turn, taken).await?;
        }
        let result = agent.drive(&mut self.turn, self.question.as_deref()).await;
        let taken = self
            .taken
            .take()
            .expect("a regeneration can only finish once");
        match self.turn.message.filter(|_| result.is_ok()) {
            Some(new) => {
                // The original may be put back on failure. Only a committed
                // replacement invalidates its introductions, even on id reuse.
                let original = taken.reply.original();
                let affected = world::atomic(&agent.db(), |conn| {
                    seed::relink(conn, &taken.seeds, new)?;
                    let keep = world::commitments::links(&message::get(conn, new)?);
                    let mut obsolete = world::commitments::links(original);
                    obsolete.retain(|id| !keep.contains(id));
                    world::commitments::retire(conn, &obsolete)?;
                    message::invalidate_summaries(conn, original)?;
                    if original.tool_calls.is_some() {
                        message::retire_introductions(conn, original.channel, &[original.id])
                    } else {
                        Ok(Vec::new())
                    }
                })?;
                if let Actor::Person(p) = &taken.reply.original().author {
                    // The original exchange was already credited. Replacing
                    // its text consumes the session budget only.
                    world::session::replied(&agent.db(), self.turn.channel, p, agent.now().ms)?;
                }
                agent.history_changed(affected);
                Ok(())
            }
            None => {
                agent.put_back(taken, &mut self.turn)?;
                result?;
                Err(Error::Invalid("the reply came out empty".into()))
            }
        }
    }
}

impl Agent {
    /// Withdraw the old reply and, on a cache hit, the model's work after
    /// its question. A cold replay never searches rendered text for a cut.
    fn take(
        &self,
        m: &message::Message,
        asked: Option<message::Message>,
        seeds: Vec<i64>,
        segment: SegmentId,
        from: Option<u32>,
    ) -> Result<Taken> {
        let (reply, entries) = world::atomic(&self.db(), |conn| {
            check_latest(conn, m, segment)?;
            if let Some(ref user) = asked
                && message::get(conn, user.id)? != *user
            {
                return Err(world::Error::Invalid("the question changed".into()));
            }
            let mut entries = Vec::new();
            if let Some(start) = from {
                entries = log::entries(conn, segment)?;
                entries.retain(|e| e.seq >= start);
                log::truncate(conn, segment, start)?;
            }
            Ok((message::WithdrawnReply::take(conn, m.id)?, entries))
        })?;
        Ok(Taken {
            reply,
            entries,
            seeds,
            segment,
            from,
            asked,
        })
    }

    /// Recreate exactly one question after a restart, rollover or eviction.
    /// Attribution, media and opening reasons come from the durable records.
    async fn replay_question(&self, turn: &mut Turn, taken: &Taken) -> Result<()> {
        let seg = taken.segment;
        let names = self.segment_names(seg)?;
        let speaker = turn.speaker.clone();
        let name = match &speaker {
            Actor::Person(p) => self.display(p.as_str())?,
            Actor::Host => self.corpus.host_name.clone(),
            Actor::User => return Err(Error::NotRegenerable("regenerate_latest")),
        };
        if let Some(&id) = taken.seeds.first() {
            let person = speaker
                .person()
                .ok_or(Error::NotRegenerable("regenerate_question"))?;
            let opening = seed::delivered_opening(&self.db(), id, turn.channel, person)?
                .ok_or(Error::NotRegenerable("regenerate_question"))?;
            if !self.append_opening(seg, turn, &opening)? {
                return Err(Error::NotRegenerable("regenerate_question"));
            }
            return Ok(());
        }

        let w = &self.corpus.wording;
        let Some(asked) = &taken.asked else {
            let key = match turn.shape {
                Shape::Interject if turn.peer_listener.is_some() => "harness.chorus",
                Shape::Interject => "harness.interject",
                Shape::Host => "harness.chorus",
                _ => "harness.opening",
            };
            let line = w.fill(key, &names, &[("name", &name)]);
            let mut lines = vec![line];
            if let Some(peer) = &turn.peer_listener {
                lines.push(self.listener_line(&names, &Actor::Person(peer.clone()))?);
            }
            lines.push(self.context_line(seg, None)?);
            return self.append_user(
                seg,
                &assemble::entry(&lines.iter().map(String::as_str).collect::<Vec<_>>()),
                None,
            );
        };
        let meta = projection::meta::MessageMeta::of(asked.attachment.as_ref());
        let image = if let Some(hash) = meta.picture {
            let (mime, bytes) = world::picture::get(&self.db(), &hash)?
                .ok_or(Error::NotRegenerable("regenerate_question"))?;
            Some(request::Image {
                file_name: meta.file_name,
                mime,
                data_base64: media::base64_encode(&bytes),
            })
        } else {
            None
        };
        let posted = crate::flows::Posted::new(
            self,
            asked.clone(),
            self.history_text(&names, asked)?,
            image,
            turn.authorized,
        );
        let mut lines = Vec::new();
        if channel::get(&self.db(), turn.channel)?.kind == ChannelKind::Group {
            lines.push(w.fill("harness.speaker", &names, &[("name", &name)]));
        }
        if speaker != Actor::Host {
            lines.extend(self.posted_material(seg, turn, &posted, &name)?);
        }
        self.user_entry(turn, seg, &posted, &lines).await
    }

    /// The old reply again, after the new one failed: its log entries at the end of the
    /// segment, the message as the channel's latest, announced like any new message.
    fn put_back(&self, taken: Taken, turn: &mut Turn) -> Result<()> {
        let conn = self.db();
        let (stored, discarded) = world::atomic(&conn, |conn| {
            let m = taken.reply.original();
            let discarded = turn.discard_draft(conn)?;
            if log::current_id(conn, m.channel)? == Some(taken.segment) {
                if let Some(from) = taken.from {
                    if message::last(conn, m.channel)?.is_none_or(|last| last.id.0 < m.id.0) {
                        log::truncate(conn, taken.segment, from)?;
                    }
                    for e in &taken.entries {
                        log::append(conn, taken.segment, e.role, &e.bytes, e.at)?;
                    }
                } else {
                    log::discard(conn, taken.segment)?;
                }
            }
            let stored = taken.reply.restore(conn)?;
            seed::relink(conn, &taken.seeds, stored.id)?;
            Ok((stored, discarded))
        })?;
        let shown = view::message(&conn, &stored, self.now().offset_min);
        drop(conn);
        if let Some(id) = discarded {
            self.emit(Event::MessageRemoved(MessageRemoved {
                channel: view::channel_id(stored.channel),
                message: view::message_id(id),
            }));
        }
        self.emit(Event::MessageAdded(MessageAdded { message: shown }));
        Ok(())
    }
}

/// A different process can post or roll over while we prepare a replacement.
/// Recheck under the write lock before truncating anything.
fn check_latest(
    conn: &world::Connection,
    m: &message::Message,
    seg: SegmentId,
) -> world::Result<()> {
    if message::last(conn, m.channel)?.as_ref() != Some(m)
        || log::current_id(conn, m.channel)? != Some(seg)
    {
        return Err(world::Error::Invalid("the conversation changed".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replacement_rechecks_the_reply_and_log_before_cutting() {
        let w = world::World::in_memory().unwrap();
        let c = channel::direct(&w, &world::PersonId::from("ann")).unwrap();
        let seg = log::open_segment(&w, c, [b"", b"", b""], "{}", None, 0).unwrap();
        let id = message::append(&w, c, &Actor::User, "one", None, None, 1).unwrap();
        let m = message::get(&w, id).unwrap();
        check_latest(&w, &m, seg).unwrap();
        let next = log::open_segment(&w, c, [b"", b"", b""], "{}", None, 2).unwrap();
        assert!(check_latest(&w, &m, seg).is_err());
        check_latest(&w, &m, next).unwrap();
        message::append(&w, c, &Actor::User, "two", None, None, 3).unwrap();
        assert!(check_latest(&w, &m, next).is_err());
    }
}
