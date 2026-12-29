//! A tool continuation can consume newer input already persisted by the
//! normal send path. The channel lock is still the only writer of its log.
//! Dropping the window (including cancellation) leaves unconsumed sends
//! to run normally. No global conversation state or background worker.
use crate::{
    agent::{Agent, Event},
    error::Result,
    flows::{Posted, original_user},
    session::Turn,
};
use futures::future::{Either, select};
use model::{Response, ToolChoice};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{mpsc, oneshot};
use world::{ChannelId, MessageId, Shape, message};

type Offer = (Posted, oneshot::Sender<Result<()>>);

#[derive(Default)]
pub(crate) struct Registry(Mutex<HashMap<ChannelId, mpsc::UnboundedSender<Offer>>>);

impl Registry {
    pub fn offer(&self, p: &Posted) -> Option<oneshot::Receiver<Result<()>>> {
        let slots = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let sender = slots.get(&p.original.channel)?;
        let (receipt, reply) = oneshot::channel();
        sender.send((p.clone(), receipt)).ok()?;
        Some(reply)
    }

    pub fn listen(&self, turn: &Turn) -> Option<Window<'_>> {
        if turn.question.is_none()
            || turn.replaying
            || turn.wrapup
            || !matches!(turn.shape, Shape::Direct | Shape::Host)
            || turn.private_request()
            || turn.speech_only()
        {
            return None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let ch = turn.channel;
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ch, tx);
        Some(Window {
            registry: self,
            ch,
            rx,
            sealed: false,
        })
    }
}

pub(crate) struct Window<'a> {
    sealed: bool,
    registry: &'a Registry,
    ch: ChannelId,
    rx: mpsc::UnboundedReceiver<Offer>,
}
impl Drop for Window<'_> {
    fn drop(&mut self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.ch);
    }
}

impl Window<'_> {
    /// A new direction may preempt a lookup answer up to its first visible
    /// delta. Once visible, preserve the streamed answer and normal queue.
    pub async fn continuation(
        &mut self,
        a: &Agent,
        turn: &mut Turn,
        choice: ToolChoice,
    ) -> Result<Response> {
        if self.sealed {
            return a.call(turn, choice).await;
        }
        loop {
            let started = Arc::new(AtomicBool::new(false));
            turn.visible = Some(started.clone());
            let before = turn.attempts;
            let previous = turn.question.as_ref().expect("an original question").id;
            let (next, receipt) = {
                // Check before dropping an in-flight request. A stale handle
                // must not spend a request or hide a valid response.
                let input = Box::pin(self.candidate(a, previous));
                let response = Box::pin(a.call(turn, choice.clone()));
                match select(input, response).await {
                    Either::Right((out, _)) => return out,
                    Either::Left((Some(p), _)) if !started.load(Ordering::Acquire) => p,
                    Either::Left((_, pending)) => {
                        return pending.await;
                    }
                }
            };
            // A dispatched request with no usage packet still counts once.
            if turn.attempts > before {
                a.interrupted_usage(turn)?;
            }
            turn.receipts.push(receipt);
            self.append(a, turn, &next).await?;
        }
    }

    async fn candidate(&mut self, a: &Agent, previous: MessageId) -> Option<Offer> {
        if self.sealed {
            return None;
        }
        while let Some((p, receipt)) = self.rx.recv().await {
            if receipt.is_closed() || p.message().0 <= previous.0 {
                continue;
            }
            let db = a.db();
            if message::get(&db, p.message()).as_ref().ok() != Some(&p.original) {
                continue;
            }
            let first = message::since(&db, self.ch, Some(previous))
                .ok()?
                .into_iter()
                .find(|m| m.author == world::Actor::User)?;
            // Never jump a queued send or inherit authority from a forward.
            if !original_user(&p.original) || first != p.original {
                self.sealed = true;
                return None;
            }
            return Some((p, receipt));
        }
        None
    }

    async fn append(&self, a: &Agent, turn: &mut Turn, p: &Posted) -> Result<()> {
        let removed = turn.discard_draft(&a.db())?;
        if let Some(id) = removed {
            a.emit_scoped(
                Event::MessageRemoved(api::events::MessageRemoved {
                    channel: crate::view::channel_id(self.ch),
                    message: crate::view::message_id(id),
                }),
                Some(turn.tag),
            );
        }
        let seg = a.current_segment(self.ch)?;
        let names = a.segment_names(seg)?;
        let mut lines = vec![a.corpus.wording.fill("harness.steer", &names, &[])];
        turn.question = Some(p.original.clone());
        if let Some(me) = turn.speaker.person() {
            let name = a.display(me.as_str())?;
            lines.extend(a.posted_material(seg, turn, p, &name)?);
        } else {
            turn.note_source = Some(p.text.clone());
        }
        a.user_entry(turn, seg, p, &lines).await
    }
}
