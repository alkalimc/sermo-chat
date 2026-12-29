//! Per-save channel lists share one atomic update. Only these keys are exposed.
use super::{ActiveSave, ApiResult, ChannelId, Engine, convert, world_err};
use world::{channel, settings};

#[derive(Clone, Copy)]
pub(super) enum Flag {
    Pin,
    Mute,
}
impl Flag {
    fn key(self) -> &'static str {
        match self {
            Self::Pin => settings::PINNED,
            Self::Mute => settings::MUTED,
        }
    }
    fn read(self, db: &world::Connection) -> world::Result<Vec<ChannelId>> {
        Ok(settings::get(db, self.key())?.unwrap_or_default())
    }
}
impl Engine {
    pub fn may_notify_channel(&self, ch: &ChannelId) -> ApiResult<bool> {
        let save = self.active_save()?;
        Ok(save.may_notify()? && !save.flagged(Flag::Mute)?.contains(ch))
    }
}
impl ActiveSave<'_> {
    pub(super) fn flagged(&self, flag: Flag) -> ApiResult<Vec<ChannelId>> {
        flag.read(&self.w()).map_err(world_err)
    }
    pub(super) fn flag(&self, flag: Flag, ch: &ChannelId, on: bool) -> ApiResult<()> {
        let id = convert::world_channel(ch)?;
        world::atomic(&self.w(), |db| {
            channel::get(db, id)?;
            let mut ids = flag.read(db)?;
            ids.retain(|p| p != ch);
            if on {
                ids.push(ch.clone());
            }
            settings::set(db, flag.key(), &ids)
        })
        .map_err(world_err)
    }
}
