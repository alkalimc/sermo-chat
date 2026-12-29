//! Local intensity has independent operator and host windows. Count request
//! rows once, token rows by raw token volume and never use provider prices.

use crate::clock::Now;
use rusqlite::Connection;

use crate::params::{Cost, Quota};
use crate::types::{ChannelId, Shape, Tier};
use crate::{Error, Result};

pub const WINDOW_MS: i64 = 3_600_000;

/// Token counts of one call, from the endpoint's `usage`. Reasoning tokens count as
/// output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub uncached: u64,
    pub cached: u64,
    pub output: u64,
}

/// Configured endpoint prices, any unit, per token. Only the ratios matter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Prices {
    pub input: f64,
    pub cached_input: f64,
    pub output: f64,
}

/// The ratios `(c, o)`: from prices when configured (and usable), else `cost.c`, `cost.o`.
pub fn ratios(prices: Option<Prices>, cost: &Cost) -> (f64, f64) {
    match prices {
        Some(p) if p.input > 0.0 && p.cached_input >= 0.0 && p.output >= 0.0 => {
            (p.cached_input / p.input, p.output / p.input)
        }
        _ => (cost.c, cost.o),
    }
}

/// Quota points: one per uncached input token, `c` per cached one, `o` per output one.
pub fn points(usage: Usage, prices: Option<Prices>, cost: &Cost) -> f64 {
    let (c, o) = ratios(prices, cost);
    usage.uncached as f64 + c * usage.cached as f64 + o * usage.output as f64
}

/// Record an ordinary token-billed call at the prices now in force.
#[allow(clippy::too_many_arguments)]
pub fn record_usage(
    conn: &Connection,
    at: i64,
    shape: Shape,
    channel: Option<ChannelId>,
    model: &str,
    usage: Usage,
    prices: Option<Prices>,
    cost: &Cost,
) -> Result<f64> {
    record_call(
        conn,
        at,
        shape,
        channel,
        model,
        usage,
        Charge::Points(points(usage, prices, cost)),
    )
}

/// The charge for a call is either its calculated token cost or a single request.
/// The usage counters are kept in both cases.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Charge {
    Points(f64),
    Request,
}

/// Write a meter row with the final charge, including any cache-write surcharge.
pub fn record_call(
    conn: &Connection,
    at: i64,
    shape: Shape,
    channel: Option<ChannelId>,
    model: &str,
    usage: Usage,
    charge: Charge,
) -> Result<f64> {
    let (pts, requests) = match charge {
        Charge::Points(p) if p.is_finite() && p >= 0.0 => (p, 0),
        Charge::Points(_) => return Err(Error::Invalid("invalid quota points".into())),
        Charge::Request => (0.0, 1),
    };
    let n = |v: u64| i64::try_from(v).map_err(|_| Error::Invalid("token count overflow".into()));
    conn.execute(
        "INSERT INTO meter(at, shape, channel, model, uncached, cached, output, points, requests)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            at,
            shape,
            channel,
            model,
            n(usage.uncached)?,
            n(usage.cached)?,
            n(usage.output)?,
            pts,
            requests
        ],
    )?;
    Ok(pts)
}

/// Diagnostic meter row. Its id is a cursor independent of wall-clock adjustments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub id: i64,
    /// When the call finished, in Unix milliseconds.
    pub at: i64,
    pub shape: String,
    pub model: String,
    pub uncached: i64,
    pub cached: i64,
    pub output: i64,
}

/// Calls in insertion order, strictly after the given meter id. Start at zero.
pub fn calls_after(conn: &Connection, after: i64) -> Result<Vec<Call>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, at, shape, model, uncached, cached, output FROM meter
         WHERE id > ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([after], |r| {
        Ok(Call {
            id: r.get(0)?,
            at: r.get(1)?,
            shape: r.get(2)?,
            model: r.get(3)?,
            uncached: r.get(4)?,
            cached: r.get(5)?,
            output: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Band {
    /// Below `quota.quiet_at`: everything as usual.
    Open,
    /// Unprompted speech and interjections are off; user-initiated calls proceed.
    Quiet,
    /// Automatic activity pauses. Manual conversations remain available.
    Exhausted,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub limit: f64,
    /// Calls made in the window.
    pub calls: f64,
    /// `calls / limit`, 0 and up.
    pub used: f64,
    /// When enough use rolls out of the window for it to leave its current band; `None`
    /// while it is open.
    pub release_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub tier: Tier,
    pub band: Band,
    /// `None` on the tier without a window.
    pub window: Option<Window>,
    /// The window's use fraction (0 without one).
    pub u: f64,
    /// When the band next improves.
    pub release_at: Option<i64>,
}

/// The kind of call about to be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    /// Anything the user started: a turn, a request and its steps, the host answering,
    /// the wrap-up of a conversation. Always allowed by local intensity settings.
    UserInitiated,
    /// A person speaking first with a seed (a due commitment included).
    Opening,
    /// One more line in a group after the addressed reply.
    Interjection,
    /// The host's line about a non-empty digest on presence.
    HostLine,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Decision {
    Allow,
    /// Blocked by the quiet band: unprompted speech is off.
    Quiet,
    /// Automatic activity is paused until `release_at`.
    Exhausted {
        release_at: Option<i64>,
    },
}

impl Decision {
    pub fn allowed(self) -> bool {
        self == Self::Allow
    }
}

fn band_of(u: f64, quota: &Quota) -> Band {
    if u >= 1.0 {
        Band::Exhausted
    } else if u >= quota.quiet_at {
        Band::Quiet
    } else {
        Band::Open
    }
}

/// Sum in raw token units before dividing once. A missing payload counts as one request.
fn rows(conn: &Connection, now: Now, quota: &Quota, host: bool) -> Result<Vec<(i64, f64)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT at, sum(CASE WHEN requests > 0 OR (uncached=0 AND cached=0 AND output=0)
             THEN ?3 ELSE 1.0*uncached + cached + output END) FROM meter
             WHERE at > ?1 AND at <= ?2 AND (shape='host')=?4 GROUP BY at ORDER BY at",
    )?;
    let rows = stmt.query_map(
        (
            (now.ms - WINDOW_MS).max(now.usage_boundary(0) - 1),
            now.ms,
            quota.call_points.max(1.),
            host,
        ),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The earliest instant at which the window's sum drops below `target`: rows leave the
/// window an hour after they were recorded.
fn release(rows: &[(i64, f64)], target: f64) -> Option<i64> {
    let mut sum: f64 = rows.iter().map(|r| r.1).sum();
    if sum < target {
        return None;
    }
    for &(at, n) in rows {
        sum -= n;
        if sum < target {
            return Some(at + WINDOW_MS);
        }
    }
    rows.last().map(|r| r.0 + WINDOW_MS)
}

pub fn status(conn: &Connection, tier: Tier, now: impl Into<Now>, quota: &Quota) -> Result<Status> {
    status_for(conn, tier, now, quota, false)
}
pub fn status_for(
    conn: &Connection,
    tier: Tier,
    now: impl Into<Now>,
    quota: &Quota,
    host: bool,
) -> Result<Status> {
    let Some(limit) = quota.window_1h.get(tier) else {
        return Ok(Status {
            tier,
            band: Band::Open,
            window: None,
            u: 0.0,
            release_at: None,
        });
    };
    let now = now.into();
    let rows = rows(conn, now, quota, host)?;
    let unit = quota.call_points.max(1.);
    let calls = rows.iter().map(|r| r.1).sum::<f64>() / unit;
    let used = if limit > 0.0 {
        calls / limit
    } else {
        f64::INFINITY
    };
    let band = band_of(used, quota);
    let target = match band {
        Band::Open => None,
        Band::Quiet => Some(limit * quota.quiet_at),
        Band::Exhausted => Some(limit * quota.quiet_at.min(1.0)),
    };
    let release_at = target
        .and_then(|t| release(&rows, t * unit))
        .map(|ms| ms.min(now.usage_boundary(1)));
    Ok(Status {
        tier,
        band,
        window: Some(Window {
            limit,
            calls,
            used,
            release_at,
        }),
        u: used,
        release_at,
    })
}

/// May a call of this kind be made now?
pub fn can_call(
    conn: &Connection,
    tier: Tier,
    kind: CallKind,
    now: impl Into<Now>,
    quota: &Quota,
) -> Result<Decision> {
    Ok(decide(
        &status_for(conn, tier, now, quota, kind == CallKind::HostLine)?,
        kind,
    ))
}

pub fn decide(status: &Status, kind: CallKind) -> Decision {
    match (status.band, kind) {
        (_, CallKind::UserInitiated) => Decision::Allow,
        (Band::Exhausted, _) => Decision::Exhausted {
            release_at: status.release_at,
        },
        (Band::Quiet, _) => Decision::Quiet,
        (Band::Open, _) => Decision::Allow,
    }
}

/// Calls per shape in the window ending at `now`, for the spending breakdown.
pub fn spent_by_shape(
    conn: &Connection,
    now: impl Into<Now>,
    _quota: &Quota,
) -> Result<Vec<(Shape, f64)>> {
    let now = now.into();
    let mut stmt = conn.prepare_cached(
        "SELECT shape, count(*) FROM meter WHERE at > ?1 AND at <= ?2 GROUP BY shape ORDER BY shape"
    )?;
    let rows = stmt.query_map(
        ((now.ms - WINDOW_MS).max(now.usage_boundary(0) - 1), now.ms),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Metered totals of one call shape over a span.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShapeTotals {
    pub unreported: u64,
    pub calls: u64,
    pub uncached: u64,
    pub cached: u64,
    pub output: u64,
    pub points: f64,
}

fn totals(r: &rusqlite::Row<'_>) -> rusqlite::Result<ShapeTotals> {
    let n = |i: usize| r.get::<_, i64>(i).map(|v| v.max(0) as u64);
    Ok(ShapeTotals {
        calls: n(1)?,
        uncached: n(2)?,
        cached: n(3)?,
        output: n(4)?,
        points: r.get(5)?,
        unreported: n(6)?,
    })
}

const TOTALS: &str = "shape, count(*), sum(uncached), sum(cached), sum(output), sum(points),
                sum(uncached = 0 AND cached = 0 AND output = 0)";

pub struct UsageRow {
    pub per_request: bool,
    pub shape: Shape,
    pub channel: Option<ChannelId>,
    pub model: String,
    pub totals: ShapeTotals,
}

/// Local analysis only. The meter has no conversation text.
pub fn usage_rows(conn: &Connection, start: i64, end: i64) -> Result<Vec<UsageRow>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {TOTALS}, channel, model, requests > 0 FROM meter
        WHERE at >= ?1 AND at < ?2 GROUP BY shape, channel, model, requests > 0"
    ))?;
    let rows = stmt.query_map((start, end), |r| {
        Ok(UsageRow {
            shape: r.get(0)?,
            channel: r.get(7)?,
            model: r.get(8)?,
            per_request: r.get(9)?,
            totals: totals(r)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn earlier_usage(conn: &Connection, start: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM meter WHERE at < ?1)",
        [start],
        |r| r.get(0),
    )?)
}

/// Totals per shape over `(since, until]`, in shape order.
pub fn totals_by_shape(
    conn: &Connection,
    since: i64,
    until: i64,
) -> Result<Vec<(Shape, ShapeTotals)>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {TOTALS} FROM meter WHERE at > ?1 AND at <= ?2 GROUP BY shape ORDER BY shape"
    ))?;
    let rows = stmt.query_map((since, until), |r| Ok((r.get::<_, Shape>(0)?, totals(r)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Cached input as a share of all input over the `span_ms` ending at `now`
/// (`inject.cache_hit`); `None` with no input.
pub fn cache_hit(conn: &Connection, now: i64, span_ms: i64) -> Result<Option<f64>> {
    let (uncached, cached): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT sum(uncached), sum(cached) FROM meter WHERE at > ?1 AND at <= ?2",
        (now - span_ms, now),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (u, c) = (uncached.unwrap_or(0) as f64, cached.unwrap_or(0) as f64);
    Ok(if u + c > 0.0 { Some(c / (u + c)) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    /// A token-billed call of `pts` points.
    fn spend(conn: &Connection, at: i64, pts: u64) {
        record_usage(
            conn,
            at,
            Shape::Direct,
            None,
            "m",
            Usage {
                uncached: pts,
                ..Usage::default()
            },
            None,
            &Cost::default(),
        )
        .unwrap();
    }

    /// A request-billed call: no points, one request.
    fn request(conn: &Connection, at: i64) {
        record_call(
            conn,
            at,
            Shape::Direct,
            None,
            "r",
            Usage::default(),
            Charge::Request,
        )
        .unwrap();
    }

    #[test]
    fn meter_cursor_follows_row_ids_even_if_the_clock_moves_back() {
        let w = world();
        spend(&w, T0, 5);
        let usage = Usage {
            uncached: 12,
            cached: 33,
            output: 2,
        };
        assert_eq!(
            record_call(&w, T0 - 1, Shape::Direct, None, "r", usage, Charge::Request).unwrap(),
            0.0
        );
        let all = calls_after(&w, 0).unwrap();
        assert_eq!(all.len(), 2);
        let first = &all[0];
        assert_eq!((first.model.as_str(), first.uncached), ("m", 5));
        let second = &all[1];
        assert_eq!(
            (second.at, second.shape.as_str(), second.model.as_str()),
            (T0 - 1, "direct", "r")
        );
        assert_eq!((second.uncached, second.cached, second.output), (12, 33, 2));
        assert_eq!(calls_after(&w, first.id).unwrap(), all[1..]);
        assert!(calls_after(&w, second.id).unwrap().is_empty());
    }

    #[test]
    fn invalid_meter_values_leave_no_partial_row() {
        let w = world();
        let add = |tokens, charge| {
            record_call(
                &w,
                T0,
                Shape::Direct,
                None,
                "r",
                Usage {
                    uncached: tokens,
                    ..Usage::default()
                },
                charge,
            )
        };
        assert!(add(u64::MAX, Charge::Request).is_err());
        for p in [-1.0, f64::INFINITY, f64::NAN] {
            assert!(add(1, Charge::Points(p)).is_err());
        }
        assert!(calls_after(&w, 0).unwrap().is_empty());
    }

    /// Middle tier at 10 calls an hour.
    fn few() -> Quota {
        let mut q = Quota {
            quiet_at: 0.8,
            ..Default::default()
        };
        q.window_1h.middle = 10.0;
        q
    }

    fn call_pts(q: &Quota) -> u64 {
        q.call_points as u64
    }

    #[test]
    fn cost_formula_with_and_without_prices() {
        let u = Usage {
            uncached: 100,
            cached: 400,
            output: 10,
        };
        assert_eq!(
            points(u, None, &Cost::default()),
            100.0 + 0.25 * 400.0 + 4.0 * 10.0
        );
        let prices = Prices {
            input: 2.0,
            cached_input: 0.2,
            output: 8.0,
        };
        assert!((points(u, Some(prices), &Cost::default()) - (100.0 + 40.0 + 40.0)).abs() < 1e-9);
        let free = Prices {
            input: 0.0,
            ..prices
        };
        assert_eq!(ratios(Some(free), &Cost::default()), (0.25, 4.0));
    }

    #[test]
    fn token_volume_is_calibrated_without_prices() {
        let w = world();
        let q = few();
        spend(&w, T0, call_pts(&q));
        spend(&w, T0, call_pts(&q) / 2);
        let st = status(&w, Tier::Middle, T0, &q).unwrap();
        assert_eq!(st.window.unwrap().calls, 1.5);
    }

    #[test]
    fn token_and_request_calls_fill_the_same_window() {
        let w = world();
        let q = few();
        for i in 0..4 {
            request(&w, T0 + i);
        }
        for i in 0..3 {
            spend(&w, T0 + 10 + i, call_pts(&q));
        }
        let st = status(&w, Tier::Middle, T0 + 100, &q).unwrap();
        assert_eq!((st.band, st.window.unwrap().calls), (Band::Open, 7.0));
        spend(&w, T0 + 20, call_pts(&q));
        assert_eq!(
            status(&w, Tier::Middle, T0 + 100, &q).unwrap().band,
            Band::Quiet
        );
    }

    #[test]
    fn bands_and_release_an_hour_later() {
        let w = world();
        let q = few();
        let s = |now| status(&w, Tier::Middle, now, &q).unwrap();
        for i in 0..7 {
            request(&w, T0 + i * 1000);
        }
        assert_eq!(s(T0 + 10_000).band, Band::Open);
        request(&w, T0 + 7000);
        let st = s(T0 + 10_000);
        assert_eq!(st.band, Band::Quiet);
        // Quiet ends once enough calls leave: 7 left is below 8.
        assert_eq!(st.release_at, Some(T0 + HOUR));
        assert_eq!(decide(&st, CallKind::UserInitiated), Decision::Allow);
        assert_eq!(decide(&st, CallKind::Opening), Decision::Quiet);
        assert_eq!(decide(&st, CallKind::Interjection), Decision::Quiet);
        assert_eq!(decide(&st, CallKind::HostLine), Decision::Quiet);
        request(&w, T0 + 8000);
        spend(&w, T0 + 9000, call_pts(&q));
        let st = s(T0 + 10_000);
        assert_eq!(st.band, Band::Exhausted);
        assert_eq!(
            st.release_at,
            Some(T0 + HOUR + 2000),
            "automatic activity resumes below the quiet threshold"
        );
        assert!(decide(&st, CallKind::UserInitiated).allowed());
        assert!(!decide(&st, CallKind::Opening).allowed());
        assert_eq!(s(T0 + HOUR).band, Band::Quiet, "9 left, 9 >= 8");
        assert_eq!(s(T0 + HOUR + 9000).band, Band::Open);
    }

    #[test]
    fn missing_usage_counts_as_one_call_but_never_fabricates_tokens() {
        let w = crate::World::in_memory().unwrap();
        record_call(
            &w,
            100,
            Shape::Host,
            None,
            "m",
            Usage::default(),
            Charge::Points(0.0),
        )
        .unwrap();
        let rows = totals_by_shape(&w, 99, 100).unwrap();
        assert_eq!(rows[0].1.unreported, 1);
        assert_eq!(rows[0].1.uncached, 0);
        assert_eq!(
            spent_by_shape(&w, 100, &Quota::default()).unwrap()[0].1,
            1.0
        );
    }

    #[test]
    fn standard_intensities_pause_only_automatic_activity_at_the_rph_limit() {
        for (tier, limit) in [(Tier::Low, 20), (Tier::Middle, 40), (Tier::High, 80)] {
            let w = world();
            let q = Quota::default();
            for _ in 0..limit - 1 {
                request(&w, T0);
            }
            assert_eq!(status(&w, tier, T0, &q).unwrap().band, Band::Open);
            request(&w, T0);
            let at_limit = status(&w, tier, T0, &q).unwrap();
            assert_eq!(at_limit.band, Band::Exhausted);
            assert!(!decide(&at_limit, CallKind::Opening).allowed());
            assert!(decide(&at_limit, CallKind::UserInitiated).allowed());
            assert_eq!(status(&w, tier, T0 + HOUR, &q).unwrap().band, Band::Open);
        }
    }
    #[test]
    fn host_and_chat_budgets_are_independent_even_on_the_same_model() {
        let w = world();
        let q = Quota::default();
        let tokens = Usage {
            uncached: 100_000,
            cached: 100_000,
            output: 40_000,
        };
        record_call(
            &w,
            T0,
            Shape::Direct,
            None,
            "shared",
            tokens,
            Charge::Request,
        )
        .unwrap();
        record_call(
            &w,
            T0,
            Shape::Host,
            None,
            "shared",
            tokens,
            Charge::Points(0.001),
        )
        .unwrap();
        let chat = status(&w, Tier::High, T0, &q).unwrap();
        assert_eq!(chat.window.unwrap().calls, 1.);
        let host = status_for(&w, Tier::High, T0, &q, true).unwrap();
        assert_eq!(host.band, Band::Exhausted);
        assert!(
            can_call(&w, Tier::High, CallKind::Opening, T0, &q)
                .unwrap()
                .allowed()
        );
        assert!(
            !can_call(&w, Tier::High, CallKind::HostLine, T0, &q)
                .unwrap()
                .allowed()
        );
    }

    #[test]
    fn exact_token_limit_and_mixed_billing_on_the_same_model() {
        let w = world();
        let q = Quota::default();
        for at in 1..=15 {
            record_call(
                &w,
                at,
                Shape::Host,
                None,
                "m",
                Usage {
                    uncached: 4000,
                    ..Default::default()
                },
                Charge::Points(4000.),
            )
            .unwrap();
        }
        let st = status_for(&w, Tier::Low, 15, &q, true).unwrap();
        assert_eq!(st.band, Band::Exhausted);
        assert_eq!(st.release_at, Some(1 + WINDOW_MS));
        assert_eq!(st.u, 1.);
        record_call(
            &w,
            16,
            Shape::Host,
            None,
            "m",
            Usage::default(),
            Charge::Request,
        )
        .unwrap();
        let rows = usage_rows(&w, 0, 17).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().find(|r| r.per_request).unwrap().totals.calls, 1);
        assert_eq!(
            rows.iter().find(|r| !r.per_request).unwrap().totals.calls,
            15
        );
    }

    #[test]
    fn both_roles_release_at_four_at_the_local_offset() {
        for offset in [-420, 330, 480] {
            let reset = Now::new(100 * crate::clock::DAY_MS, offset).usage_boundary(0);
            let now = Now::new(reset - 1, offset);
            let w = world();
            let mut q = Quota::default();
            q.window_1h.high = 1.;
            request(&w, now.ms);
            record_call(
                &w,
                now.ms,
                Shape::Host,
                None,
                "m",
                Usage::default(),
                Charge::Request,
            )
            .unwrap();
            for host in [true, false] {
                assert_eq!(
                    status_for(&w, Tier::High, now, &q, host)
                        .unwrap()
                        .release_at,
                    Some(reset)
                );
                assert_eq!(
                    status_for(&w, Tier::High, now.at(reset), &q, host)
                        .unwrap()
                        .u,
                    0.
                );
            }
            assert!(spent_by_shape(&w, now.at(reset), &q).unwrap().is_empty());
            assert_ne!(now.usage_date(), now.at(reset).usage_date());
            assert_eq!(now.at(reset).local_minute(), 240);
        }
    }

    #[test]
    fn ultra_has_no_window() {
        let w = world();
        spend(&w, T0, 1_000_000_000);
        let st = status(&w, Tier::Ultra, T0, &Quota::default()).unwrap();
        assert_eq!((st.band, st.window), (Band::Open, None));
        assert!(
            can_call(&w, Tier::Ultra, CallKind::Opening, T0, &Quota::default())
                .unwrap()
                .allowed()
        );
    }

    #[test]
    fn breakdown_and_cache_hit() {
        let w = world();
        let q = Quota::default();
        record_usage(
            &w,
            T0,
            Shape::Wrapup,
            None,
            "m",
            Usage {
                uncached: 10,
                cached: 30,
                output: 0,
            },
            None,
            &Cost::default(),
        )
        .unwrap();
        spend(&w, T0, 3000);
        request(&w, T0);
        let by = spent_by_shape(&w, T0, &q).unwrap();
        assert_eq!(by, vec![(Shape::Direct, 2.0), (Shape::Wrapup, 1.0)]);
        assert_eq!(cache_hit(&w, T0, WINDOW_MS).unwrap(), Some(30.0 / 3040.0));
        assert_eq!(cache_hit(&w, T0 - DAY, WINDOW_MS).unwrap(), None);
    }
}
