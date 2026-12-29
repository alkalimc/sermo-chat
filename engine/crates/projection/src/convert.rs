//! Engine values to seam types and back. Ids cross as strings; a string that does not
//! parse names nothing, so it is [`ApiError::NotFound`].

use world::quota::{self, Band};

use api::error::{ApiError, ApiResult};
use api::types::{self as t, Author, Timestamp};
use api::views::{self as v, CallShape, QuotaBand, QuotaWindow};

/// RFC 3339 at the user's offset, whole seconds: `2026-01-02T03:04:05+08:00`.
pub fn ts(ms: i64, offset_min: i32) -> Timestamp {
    timestamp(ms, offset_min, chrono::SecondsFormat::Secs)
}

/// Preserve subsecond ordering for file activity displayed in save pickers.
pub fn ts_millis(ms: i64, offset_min: i32) -> Timestamp {
    timestamp(ms, offset_min, chrono::SecondsFormat::Millis)
}

fn timestamp(ms: i64, offset_min: i32, precision: chrono::SecondsFormat) -> Timestamp {
    let offset = offset_min
        .checked_mul(60)
        .and_then(chrono::FixedOffset::east_opt)
        .unwrap_or_else(|| chrono::FixedOffset::east_opt(0).expect("zero offset"));
    let at = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    Timestamp(at.with_timezone(&offset).to_rfc3339_opts(precision, false))
}

macro_rules! ids {
    ($($to:ident / $from:ident: $world:ident),* $(,)?) => {$(
        pub fn $to(id: world::$world) -> t::$world {
            t::$world(id.0.to_string())
        }

        pub fn $from(id: &t::$world) -> ApiResult<world::$world> {
            id.0.parse().map(world::$world).map_err(|_| ApiError::NotFound)
        }
    )*};
}

ids! {
    channel_id / world_channel: ChannelId,
    message_id / world_message: MessageId,
    fact_id / world_fact: FactId,
}

pub fn person_id(p: &world::PersonId) -> t::PersonId {
    t::PersonId(p.0.clone())
}

pub fn world_person(p: &t::PersonId) -> world::PersonId {
    world::PersonId(p.0.clone())
}

pub fn author(a: &world::Actor) -> Author {
    match a {
        world::Actor::User => Author::User,
        world::Actor::Host => Author::Host,
        world::Actor::Person(p) => Author::Person { id: person_id(p) },
    }
}

pub fn mode(m: world::Mode) -> t::Mode {
    match m {
        world::Mode::Enabled => t::Mode::Enabled,
        world::Mode::Frozen => t::Mode::Frozen,
        world::Mode::Disabled => t::Mode::Disabled,
    }
}

pub fn world_mode(m: t::Mode) -> world::Mode {
    match m {
        t::Mode::Enabled => world::Mode::Enabled,
        t::Mode::Frozen => world::Mode::Frozen,
        t::Mode::Disabled => world::Mode::Disabled,
    }
}

pub fn tier(x: world::Tier) -> t::Tier {
    match x {
        world::Tier::Low => t::Tier::Low,
        world::Tier::Middle => t::Tier::Middle,
        world::Tier::High => t::Tier::High,
        world::Tier::Ultra => t::Tier::Ultra,
    }
}

pub fn world_tier(x: t::Tier) -> world::Tier {
    match x {
        t::Tier::Low => world::Tier::Low,
        t::Tier::Middle => world::Tier::Middle,
        t::Tier::High => world::Tier::High,
        t::Tier::Ultra => world::Tier::Ultra,
    }
}

pub fn citation(c: &world::Citation) -> t::Citation {
    t::Citation {
        page: c.page.clone(),
        revid: c.revid,
        span_from: c.span_from,
        span_to: c.span_to,
        chunk_id: c.chunk_id.clone(),
    }
}

/// A unit's portable pointer.
#[cfg(feature = "messages")]
pub fn unit_citation(u: &folio::Unit) -> t::Citation {
    let c = stored_citation(u);
    t::Citation {
        page: c.page,
        revid: c.revid,
        span_from: c.span_from,
        span_to: c.span_to,
        chunk_id: c.chunk_id,
    }
}

/// Clamp out-of-range source offsets consistently for stored and live citations.
#[cfg(feature = "messages")]
pub fn stored_citation(u: &folio::Unit) -> world::Citation {
    let n = |x: Option<i64>| u32::try_from(x.unwrap_or(0).max(0)).unwrap_or(u32::MAX);
    world::Citation {
        page: u.page.clone(),
        revid: n(u.revid),
        span_from: n(u.span_from),
        span_to: n(u.span_to),
        chunk_id: u.id.clone(),
    }
}

#[cfg(feature = "messages")]
pub fn confidence(l: index::Level) -> t::Confidence {
    match l {
        index::Level::High => t::Confidence::High,
        index::Level::Medium => t::Confidence::Medium,
        index::Level::Low => t::Confidence::Low,
    }
}

pub fn fact_kind(k: world::FactKind) -> v::FactKind {
    match k {
        world::FactKind::Fact => v::FactKind::Fact,
        world::FactKind::Plan => v::FactKind::Plan,
        world::FactKind::Event => v::FactKind::Event,
        world::FactKind::Hurt => v::FactKind::Hurt,
    }
}

pub fn fact_outcome(o: world::Outcome) -> v::FactOutcome {
    match o {
        world::Outcome::Raised => v::FactOutcome::Raised,
        world::Outcome::Done => v::FactOutcome::Done,
        world::Outcome::Dropped => v::FactOutcome::Dropped,
        world::Outcome::Lapsed => v::FactOutcome::Lapsed,
    }
}

pub fn fact_owner(o: world::Owner) -> v::FactOwner {
    match o {
        world::Owner::User => v::FactOwner::User,
        world::Owner::Person => v::FactOwner::Person,
        world::Owner::Both => v::FactOwner::Both,
    }
}

pub fn fact_scope(s: v::FactScope) -> world::fact::Scope {
    use world::fact::Scope;
    match s {
        v::FactScope::All => Scope::All,
        v::FactScope::World => Scope::World,
        v::FactScope::Own => Scope::Own,
        v::FactScope::Plan => Scope::Plan,
        v::FactScope::Hurt => Scope::Hurt,
        v::FactScope::Deleted => Scope::Deleted,
    }
}

pub fn origin(o: world::Origin) -> v::Origin {
    match o {
        world::Origin::User => v::Origin::User,
        world::Origin::System => v::Origin::System,
    }
}

/// Spending in the shapes the UI knows; an interjection is group talk.
pub fn call_shape(s: world::Shape) -> CallShape {
    match s {
        world::Shape::Direct => CallShape::Direct,
        world::Shape::Group | world::Shape::Interject => CallShape::Group,
        world::Shape::Opening => CallShape::Opening,
        world::Shape::Host => CallShape::Host,
        world::Shape::Wrapup => CallShape::Wrapup,
    }
}

fn daily(shape: world::Shape, row: quota::ShapeTotals) -> v::DailyUsage {
    v::DailyUsage {
        shape: call_shape(shape),
        calls: u32::try_from(row.calls).unwrap_or(u32::MAX),
        unreported: u32::try_from(row.unreported).unwrap_or(u32::MAX),
        uncached: row.uncached as f64,
        cached: row.cached as f64,
        output: row.output as f64,
    }
}

/// Bound the requested span, use indexed half-open intervals, and include
/// empty dates so that the graph cannot silently skip a quiet day.
pub fn usage_history(
    conn: &world::Connection,
    now: world::clock::Now,
    days: u32,
    offset: u32,
) -> ApiResult<v::UsageHistory> {
    if !matches!(days, 7 | 30) || offset > 36500 {
        return Err(ApiError::Invalid {
            field: "range".into(),
        });
    }
    let first = -((days + offset - 1) as i32);
    let start = now.usage_boundary(first);
    let mut result = v::UsageHistory {
        days: Vec::new(),
        earlier: quota::earlier_usage(conn, start).map_err(world_err)?,
    };
    for i in 0..days {
        let index = first + i as i32;
        let day = now.usage_boundary(index);
        let end = now.usage_boundary(index + 1).min(now.ms + 1);
        let rows = quota::usage_rows(conn, day, end)
            .map_err(world_err)?
            .into_iter()
            .map(|r| v::UsageRow {
                billing: if r.per_request {
                    api::endpoints::Billing::Request
                } else {
                    api::endpoints::Billing::Token
                },
                model: r.model,
                channel: r.channel.map(channel_id),
                usage: daily(r.shape, r.totals),
            })
            .collect();
        result.days.push(v::UsageDay {
            date: ts(day, now.offset_min).0[..10].to_owned(),
            rows,
        });
    }
    Ok(result)
}

/// The quota panel: band, the window, and the calls spent per shape in it.
pub fn quota_status(
    conn: &world::Connection,
    status: &quota::Status,
    now: world::clock::Now,
    params: &world::params::Params,
) -> world::Result<v::QuotaStatus> {
    let pace = params.pacing.get(status.tier);
    let mut spent: Vec<v::ShapeSpend> = Vec::new();
    for (shape, calls) in quota::spent_by_shape(conn, now, &params.quota)? {
        let shape = call_shape(shape);
        match spent.iter_mut().find(|s| s.shape == shape) {
            Some(s) => s.calls += calls,
            None => spent.push(v::ShapeSpend { shape, calls }),
        }
    }
    let mut today: Vec<v::DailyUsage> = Vec::new();
    for (shape, row) in
        quota::totals_by_shape(conn, now.usage_boundary(0).saturating_sub(1), now.ms)?
    {
        let row = daily(shape, row);
        if let Some(sum) = today.iter_mut().find(|r| r.shape == row.shape) {
            sum.calls = sum.calls.saturating_add(row.calls);
            sum.unreported = sum.unreported.saturating_add(row.unreported);
            sum.uncached += row.uncached;
            sum.cached += row.cached;
            sum.output += row.output;
        } else {
            today.push(row);
        }
    }
    let host = quota::status_for(conn, status.tier, now, &params.quota, true)?;
    let window = |w: &quota::Window| QuotaWindow {
        calls: w.calls,
        limit: w.limit,
        used: w.used,
        release_at: w.release_at.map(|ms| ts(ms, now.offset_min)),
    };
    Ok(v::QuotaStatus {
        today,
        tier: tier(status.tier),
        band: match status.band {
            Band::Open => QuotaBand::Open,
            Band::Quiet => QuotaBand::Quiet,
            Band::Exhausted => QuotaBand::Exhausted,
        },
        window: status.window.as_ref().map(window),
        host_window: host.window.as_ref().map(window),
        tokens_per_request: params.quota.call_points.max(1.),
        spent,
        visits_per_day: pace.daily_total,
        visits_today: world::seed::delivered_count(conn, None, now.usage_boundary(0), now.ms)?,
        away_slots: world::away::spent_slots(conn, now)?,
    })
}

/// How a world error crosses the seam. Validation the api does itself names its own
/// field; what is left here is the world refusing a request as a whole.
pub fn world_err(e: world::Error) -> ApiError {
    match e {
        world::Error::NotFound { .. } => ApiError::NotFound,
        world::Error::Locked => ApiError::Locked,
        world::Error::Incompatible => ApiError::Invalid {
            field: "save_contract".into(),
        },
        world::Error::Old { .. } => ApiError::NeedsMigration {
            command: "sermo-migrate <save> --in-place".into(),
        },
        world::Error::TooNew { .. } => ApiError::NewerSave,
        world::Error::Disabled(p) => ApiError::Disabled {
            person: person_id(&p),
        },
        world::Error::Invalid(_)
        | world::Error::NotParticipant { .. }
        | world::Error::ChannelClosed(_) => ApiError::Invalid {
            field: "request".into(),
        },
        other => ApiError::Io {
            detail: other.to_string(),
        },
    }
}

/// A stored message as the UI renders it.
#[cfg(feature = "messages")]
pub fn message(
    conn: &world::Connection,
    m: &world::message::Message,
    offset_min: i32,
) -> v::Message {
    let origins = crate::meta::ForwardOrigins::load(conn, std::slice::from_ref(m));
    message_in(conn, m, offset_min, &origins)
}

#[cfg(feature = "messages")]
pub fn messages(
    conn: &world::Connection,
    rows: &[world::message::Message],
    offset_min: i32,
) -> Vec<v::Message> {
    let origins = crate::meta::ForwardOrigins::load(conn, rows);
    rows.iter()
        .map(|m| message_in(conn, m, offset_min, &origins))
        .collect()
}

#[cfg(feature = "messages")]
pub fn message_in(
    conn: &world::Connection,
    m: &world::message::Message,
    offset_min: i32,
    origins: &crate::meta::ForwardOrigins,
) -> v::Message {
    let meta = crate::meta::MessageMeta::of(m.attachment.as_ref());
    let (attachment, picture_lost) = crate::meta::picture_of(conn, &meta);
    let (forwarded_from, reply) = crate::meta::links_of(conn, m, &meta);
    let actions = crate::meta::actions(m.tool_calls.as_ref())
        .map(|(_, action)| action)
        .collect();
    v::Message {
        anchor_fingerprint: world::scene::fingerprint(m),
        progress_for: m
            .attachment
            .as_ref()
            .and_then(|v| v.get("progress_for"))
            .and_then(|v| v.as_i64())
            .map(|id| message_id(world::MessageId(id))),
        id: message_id(m.id),
        channel: channel_id(m.channel),
        author: author(&m.author),
        text: m.text.clone(),
        actions,
        attachment,
        picture_lost,
        file_name: meta.file_name.clone(),
        cites: meta.cites.iter().map(citation).collect(),
        confidence: meta.confidence.map(confidence),
        forwarded_from,
        forward_origin: origins.link(m, &meta),
        reply: reply.map(Box::new),
        original_at: meta.original_at.map(|ms| ts(ms, offset_min)),
        service: meta.service,
        at: ts(m.at, offset_min),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_carry_the_offset_and_parse_back() {
        assert_eq!(ts(0, 0).0, "1970-01-01T00:00:00+00:00");
        assert_eq!(ts(0, 480).0, "1970-01-01T08:00:00+08:00");
        assert_eq!(ts(0, -90).0, "1969-12-31T22:30:00-01:30");
    }

    #[test]
    fn ids_round_trip_and_garbage_is_not_found() {
        assert_eq!(
            world_channel(&channel_id(world::ChannelId(7))),
            Ok(world::ChannelId(7))
        );
        assert_eq!(
            world_message(&t::MessageId::from("x")),
            Err(ApiError::NotFound)
        );
    }
}

#[cfg(test)]
mod analytics_tests {
    use super::*;
    #[test]
    fn history_has_local_four_am_boundaries_no_overlap_and_no_future_usage() {
        use world::{
            Shape, World,
            clock::{DAY_MS, Now},
        };
        let now = Now::new(30 * DAY_MS, 480);
        let w = World::in_memory().unwrap();
        let start = now.usage_boundary(0);
        for at in [start - 7 * DAY_MS, start - 1, start, now.ms, now.ms + 1] {
            quota::record_call(
                &w,
                at,
                Shape::Direct,
                None,
                "demo",
                quota::Usage {
                    output: 15,
                    ..Default::default()
                },
                quota::Charge::Request,
            )
            .unwrap();
        }
        let h = usage_history(&w, now, 7, 0).unwrap();
        assert_eq!(h.days.len(), 7);
        assert!(h.earlier && h.days[0].rows.is_empty());
        assert_eq!(h.days[5].rows[0].usage.calls, 1);
        assert_eq!(h.days[6].rows[0].usage.calls, 2);
        assert_eq!(h.days[6].rows[0].usage.output, 30.);
        let prev = usage_history(&w, now, 7, 7).unwrap();
        assert_eq!(prev.days[6].rows[0].usage.calls, 1);
        assert!(!prev.earlier);
        assert!(usage_history(&w, now, 365, 0).is_err());
    }
}
