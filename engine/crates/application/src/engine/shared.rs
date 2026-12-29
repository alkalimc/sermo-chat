//! Cross-history navigation. Opening the panel only reads metadata. Resolve an image
//! again at preview time so a change of mode or a deletion takes effect immediately.
use super::ActiveSave;
use api::{
    error::ApiResult,
    types::{ChannelId, MessageId},
    views::SharedItem,
};
use projection::{
    convert::{self, world_err},
    meta::MessageMeta,
};
use std::collections::HashSet;
use world::{Actor, channel, message};

struct Access {
    channel: world::ChannelId,
    hidden: HashSet<world::PersonId>,
}

impl Access {
    fn get(w: &world::Connection, channel: &ChannelId) -> ApiResult<Option<Self>> {
        let id = convert::world_channel(channel)?;
        let ch = channel::get(w, id).map_err(world_err)?;
        let hidden = world::bond::with_mode(w, world::Mode::Disabled)
            .map_err(world_err)?
            .into_iter()
            .collect();
        let access = Self {
            channel: id,
            hidden,
        };
        // A disabled group is read-only. In a direct chat the owner determines
        // visibility, while temporary guests only affect their own messages.
        if ch.deleted_at.is_some() || ch.owner.as_ref().is_some_and(|p| access.excluded(p)) {
            return Ok(None);
        }
        Ok(Some(access))
    }

    fn excluded(&self, actor: &Actor) -> bool {
        actor.person().is_some_and(|p| self.hidden.contains(p))
    }

    fn visible(&self, m: &message::Message) -> Option<(MessageMeta, Option<Actor>)> {
        if m.channel != self.channel || self.excluded(&m.author) {
            return None;
        }
        let meta = MessageMeta::of(m.attachment.as_ref());
        let source = meta.forwarded_from.as_deref().map(Actor::parse);
        if meta.service || source.as_ref().is_some_and(|a| self.excluded(a)) {
            return None;
        }
        Some((meta, source))
    }
}

impl ActiveSave<'_> {
    pub(super) fn shared_items_impl(&self, channel: &ChannelId) -> ApiResult<Vec<SharedItem>> {
        let offset = self.now().offset_min;
        let w = self.w();
        let Some(access) = Access::get(&w, channel)? else {
            return Ok(Vec::new());
        };
        let mut rows = Vec::new();
        message::shared_candidates(&w, access.channel, |m| {
            let Some((meta, source)) = access.visible(&m) else {
                return Ok(());
            };
            let stored = match meta.picture.as_deref() {
                Some(hash) if !meta.picture_lost => world::picture::exists(&w, hash)?,
                _ => false,
            };
            let link_text = m.text.contains("://").then_some(m.text);
            if stored || link_text.is_some() {
                rows.push(SharedItem {
                    id: convert::message_id(m.id),
                    author: convert::author(&m.author),
                    forwarded_from: source.as_ref().map(convert::author),
                    at: convert::ts(m.at, offset),
                    photo: stored && meta.file_name.is_none(),
                    file_name: meta.file_name.filter(|_| stored),
                    link_text,
                });
            }
            Ok(())
        })
        .map_err(world_err)?;
        Ok(rows)
    }

    pub(super) fn shared_photo_bytes(
        &self,
        channel: &ChannelId,
        message: &MessageId,
    ) -> ApiResult<Option<Vec<u8>>> {
        let w = self.w();
        let Some(access) = Access::get(&w, channel)? else {
            return Ok(None);
        };
        let m = message::get(&w, convert::world_message(message)?).map_err(world_err)?;
        let Some((meta, _)) = access.visible(&m) else {
            return Ok(None);
        };
        let Some(hash) = meta
            .picture
            .filter(|_| !meta.picture_lost && meta.file_name.is_none())
        else {
            return Ok(None);
        };
        Ok(world::picture::get(&w, &hash)
            .map_err(world_err)?
            .map(|(_, bytes)| bytes))
    }
}
