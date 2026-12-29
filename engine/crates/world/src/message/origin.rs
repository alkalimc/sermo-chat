//! Optional navigation metadata. A copied message outlives its original.
use super::{Actor, ChannelId, Connection, Message, MessageId, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardOrigin {
    pub channel: ChannelId,
    pub id: MessageId,
    // A rewind or another writer can reuse a row id.
    fingerprint: String,
}

impl ForwardOrigin {
    pub fn new(m: &Message) -> Self {
        Self {
            channel: m.channel,
            id: m.id,
            fingerprint: crate::scene::fingerprint(m),
        }
    }

    /// A pending forward may point at a copy, but must still name the exact
    /// visible row that the user reviewed, even after changing conversations.
    pub fn available(conn: &Connection, sources: &[(ChannelId, MessageId, &str)]) -> Result<bool> {
        let ids = sources.iter().map(|(_, id, _)| *id).collect::<Vec<_>>();
        let rows = visible(conn, &ids, true)?;
        Ok(!ids.is_empty()
            && sources.iter().all(|(ch, id, tag)| {
                rows.get(id)
                    .is_some_and(|(_, live)| live.channel == *ch && live.fingerprint == *tag)
            }))
    }
}

/// Resolve an entire page with one indexed lookup per distinct source, never
/// loading the picture bytes, citations, tool calls or full channel rosters.
pub fn visible_originals(
    conn: &Connection,
    ids: &[MessageId],
) -> Result<HashMap<MessageId, (Actor, ForwardOrigin)>> {
    visible(conn, ids, false)
}

fn visible(
    conn: &Connection,
    ids: &[MessageId],
    allow_copies: bool,
) -> Result<HashMap<MessageId, (Actor, ForwardOrigin)>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    // Old direct channels lack direct_with. Start their fallback lookup
    // with the channel's participants, never the user's entire bond list.
    let mut stmt = conn.prepare_cached(
        "SELECT m.id, m.channel, m.author, m.at, m.text
         FROM message m JOIN channel c ON c.id = m.channel
         LEFT JOIN bond sender ON sender.a = 'user' AND sender.b = m.author
         LEFT JOIN bond owner ON owner.a = 'user' AND owner.b = c.direct_with
         WHERE m.id IN (SELECT value FROM json_each(?1))
           AND c.deleted_at IS NULL AND c.mode <> 'disabled'
           AND sender.mode IS NOT 'disabled' AND owner.mode IS NOT 'disabled'
           AND (c.kind <> 'direct' OR c.direct_with IS NOT NULL OR NOT EXISTS (
               SELECT 1 FROM channel_participant p
               CROSS JOIN bond b ON b.a = 'user' AND b.b = p.participant
               WHERE p.channel = c.id AND b.mode = 'disabled'))
           AND json_extract(m.attachment, '$.service') IS NOT 1
           AND NOT EXISTS (SELECT 1 FROM bond b WHERE b.a = 'user' AND b.mode = 'disabled'
               AND b.b = json_extract(m.attachment, '$.forwarded_from'))
           AND (?2 OR (json_extract(m.attachment, '$.forwarded_from') IS NULL
               AND json_extract(m.attachment, '$.original_at') IS NULL
               AND json_extract(m.attachment, '$.forward_origin') IS NULL))",
    )?;
    Ok(stmt
        .query_map((serde_json::to_string(ids)?, allow_copies), |row| {
            let id = row.get(0)?;
            let author: Actor = row.get(2)?;
            let fingerprint = crate::scene::fingerprint_parts(
                author.as_str(),
                row.get(3)?,
                &row.get::<_, String>(4)?,
            );
            Ok((
                id,
                (
                    author,
                    ForwardOrigin {
                        id,
                        channel: row.get(1)?,
                        fingerprint,
                    },
                ),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}
