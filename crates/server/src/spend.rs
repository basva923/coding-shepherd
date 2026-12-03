//! What was spent: tokens, model calls and cost, per project and per day.
//!
//! Agents say what they use as they work: a `usage` event per model call,
//! and a `cost` event with the running total of a session (dollars for
//! Claude Code; premium requests and AI credits for GitHub Copilot). A
//! session's summary adds those up for the session. This is the same, kept
//! over time: a ledger of what every quarter of an hour cost, per project,
//! agent and model (`store::spend_*`).
//!
//! - **Written with the events it is counted from**, in the same
//!   transaction, from the same pass that folds them into the session
//!   ([`Ledger`]). An event that arrives twice is counted once, because it
//!   is stored once.
//! - **It outlives the sessions.** Deleting a session deletes its trace; what
//!   it cost was still spent.
//! - **A day is the owner's day.** The ledger is kept in quarters of an hour
//!   of UTC — time zones differ by as little as that — and put into days of
//!   the owner's time zone when it is asked for ([`report`]). Changing the
//!   zone changes what counts as a day, also for the past.
//! - **Units are not added up.** Dollars, premium requests, credits and
//!   tokens are what agents count in; what a premium request costs is
//!   between the owner and GitHub. They are reported side by side.

use crate::app::app;
use crate::http::{Api, ApiError};
use crate::store::{self, SessionRow};
use crate::tz::{Zone, civil_from_days};
use salvo::prelude::*;
use serde::Serialize;
use serde_json::{Value, json};
use shepherd_protocol::{Event, kind, now_ms};
use std::collections::HashMap;

/// The ledger is kept per quarter of an hour.
pub const BUCKET_MS: i64 = 15 * 60 * 1000;
const DAY: i64 = 86_400;
/// What one event may add to a count: more is not a number of tokens.
const MAX_PER_EVENT: u64 = 1_000_000_000_000;
/// The days a report covers when it is not said, and at most.
const DEFAULT_DAYS: i64 = 98;
const MAX_DAYS: i64 = 800;

/// Where and when something was spent.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    /// The quarter of an hour, counted from the epoch.
    pub bucket: i64,
    /// Empty for Shepherd's own conversations.
    pub project_id: String,
    /// The agent.
    pub backend: String,
    pub model: String,
}

/// What was spent, in every unit agents count in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Amount {
    /// Model calls.
    pub calls: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    /// Premium requests (GitHub Copilot).
    pub premium: f64,
    /// AI credits, in billionths (GitHub Copilot).
    pub credits_nano: u64,
    /// US dollars (Claude Code).
    pub usd: f64,
}

impl Amount {
    fn add(&mut self, other: &Amount) {
        self.calls = self.calls.saturating_add(other.calls);
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
        self.premium += other.premium;
        self.credits_nano = self.credits_nano.saturating_add(other.credits_nano);
        self.usd += other.usd;
    }

    fn is_nothing(&self) -> bool {
        *self == Amount::default()
    }
}

/// The running totals a `cost` event reports, as far as they are amounts:
/// the numbers come from a worker.
pub struct Totals {
    pub premium: f64,
    pub credits_nano: u64,
    pub usd: f64,
}

impl Totals {
    pub fn of(data: &Value) -> Totals {
        let sane = |key: &str| data.get(key).and_then(Value::as_f64).filter(|x| x.is_finite() && (0.0..1e9).contains(x)).unwrap_or(0.0);
        Totals {
            premium: sane("premium_requests"),
            credits_nano: data.get("credits_nano").and_then(Value::as_u64).filter(|n| *n < 1_000_000_000_000_000).unwrap_or(0),
            usd: sane("usd"),
        }
    }
}

/// A name a worker gave (an agent, a model), as the ledger keeps it.
fn plain(name: &str, max: usize) -> String {
    name.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// What a batch of events spent, to be written with them.
#[derive(Default)]
pub struct Ledger {
    entries: HashMap<Key, Amount>,
}

impl Ledger {
    /// Count an event of `session`, as the session stands *before* the event
    /// is folded into it: what a running total adds is its distance from
    /// the session's.
    pub fn note(&mut self, session: &SessionRow, event: &Event, now: i64) {
        let data = &event.data;
        let (model, amount) = match event.kind.as_str() {
            kind::USAGE => {
                let count = |key: &str| data.get(key).and_then(Value::as_u64).unwrap_or(0).min(MAX_PER_EVENT);
                let amount = Amount {
                    calls: 1,
                    input: count("input"),
                    output: count("output"),
                    cache_read: count("cache_read"),
                    cache_write: count("cache_write"),
                    reasoning: count("reasoning"),
                    ..Default::default()
                };
                (data.get("model").and_then(Value::as_str).filter(|model| !model.is_empty()), amount)
            }
            kind::COST => {
                let totals = Totals::of(data);
                let amount = Amount {
                    premium: (totals.premium - session.cost).max(0.0),
                    credits_nano: totals.credits_nano.saturating_sub(session.credits_nano),
                    usd: (totals.usd - session.cost_usd).max(0.0),
                    ..Default::default()
                };
                (None, amount)
            }
            _ => return,
        };
        if amount.is_nothing() {
            return;
        }
        let model = model.or(session.model.as_deref()).or(session.spec.model.as_deref()).unwrap_or_default();
        let key = Key {
            // When it happened, as the worker says; never in the future.
            bucket: event.ts.clamp(0, now.max(0)) / BUCKET_MS,
            project_id: session.project_id.clone().unwrap_or_default(),
            backend: plain(&session.spec.backend, 40),
            model: plain(model, 100),
        };
        self.entries.entry(key).or_default().add(&amount);
    }

    pub fn into_entries(self) -> Vec<(Key, Amount)> {
        self.entries.into_iter().collect()
    }
}

/// What was spent on a day, in a project, with an agent and a model.
#[derive(Debug, PartialEq, Serialize)]
pub struct Row {
    /// The day, in the owner's time zone: `2026-12-02`. Absent from totals.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub day: String,
    pub project_id: String,
    pub backend: String,
    pub model: String,
    #[serde(flatten)]
    pub amount: Amount,
}

/// What was spent over the last days, and in all.
#[derive(Debug, Serialize)]
pub struct Report {
    /// The days covered, oldest first; the last one is today.
    pub days: Vec<String>,
    /// Only what was spent: a day, project or model without anything has no row.
    pub rows: Vec<Row>,
    /// Everything ever spent.
    pub total: Vec<Row>,
}

fn day_name(day: i64) -> String {
    let (year, month, date) = civil_from_days(day);
    format!("{year:04}-{month:02}-{date:02}")
}

/// The last `days` days of the zone at `now` (milliseconds): for each the
/// moment it starts, and after the last of them the moment it ends.
fn day_starts(zone: &Zone, now: i64, days: i64) -> (i64, Vec<i64>) {
    let seconds = now.div_euclid(1000);
    let today = (seconds + zone.offset_at(seconds) as i64).div_euclid(DAY);
    let first = today - (days - 1);
    (first, (first..=today + 1).map(|day| zone.to_moment(day * DAY) * 1000).collect())
}

/// Put the ledger into days. `entries`: the ledger from the first day on.
fn by_day(entries: Vec<(Key, Amount)>, first: i64, starts: &[i64]) -> Vec<Row> {
    let mut days: HashMap<(usize, String, String, String), Amount> = HashMap::new();
    let last = starts.len().saturating_sub(2);
    for (key, amount) in entries {
        let moment = key.bucket * BUCKET_MS;
        if moment < starts[0] {
            continue;
        }
        // What a worker's clock put beyond today belongs to today.
        let index = (starts.partition_point(|start| *start <= moment) - 1).min(last);
        days.entry((index, key.project_id, key.backend, key.model)).or_default().add(&amount);
    }
    let mut rows: Vec<Row> = days
        .into_iter()
        .map(|((index, project_id, backend, model), amount)| Row { day: day_name(first + index as i64), project_id, backend, model, amount })
        .collect();
    rows.sort_by(|a, b| (&a.day, &a.project_id, &a.backend, &a.model).cmp(&(&b.day, &b.project_id, &b.backend, &b.model)));
    rows
}

/// What was spent in the last `days` days of `zone`, and ever.
pub async fn report(zone: Zone, now: i64, days: i64) -> Result<Report, String> {
    let days = days.clamp(1, MAX_DAYS);
    let (first, starts) = day_starts(&zone, now, days);
    let hub = &app().hub;
    // The ledger is written behind the events: see what was just counted.
    hub.db.flush().await;
    let from = starts[0].div_euclid(BUCKET_MS);
    let (entries, totals) = hub.db.read(move |c| Ok((store::spend_since(c, from)?, store::spend_totals(c)?))).await?;
    let mut total: Vec<Row> = totals
        .into_iter()
        .map(|(key, amount)| Row { day: String::new(), project_id: key.project_id, backend: key.backend, model: key.model, amount })
        .collect();
    total.sort_by(|a, b| (&a.project_id, &a.backend, &a.model).cmp(&(&b.project_id, &b.backend, &b.model)));
    Ok(Report { days: (first..first + days).map(day_name).collect(), rows: by_day(entries, first, &starts), total })
}

/// `GET /api/spend?days=` — what was spent per day, project, agent and
/// model over the last days (in the owner's time zone), and in all.
async fn read(req: &mut Request) -> Api {
    let days = req.query::<i64>("days").unwrap_or(DEFAULT_DAYS);
    let report = report(app().routines.zone(), now_ms(), days).await.map_err(ApiError::internal)?;
    Ok(json!({"timezone": crate::routines::zone_name(), "days": report.days, "rows": report.rows, "total": report.total}))
}
crate::endpoint!(read_handler => read);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tz::days_from_civil;

    fn event(ts: i64, kind: &str, data: Value) -> Event {
        Event { seq: 1, ts, kind: kind.into(), data }
    }

    fn session() -> SessionRow {
        let mut session = crate::hub::tests::blank_session();
        session.project_id = Some("prj_shop".into());
        session.spec.backend = "claude".into();
        session
    }

    #[test]
    fn events_are_counted_as_what_they_add() {
        let mut session = session();
        let mut ledger = Ledger::default();
        let now = 10 * BUCKET_MS;
        let quarter = 3 * BUCKET_MS;
        ledger.note(&session, &event(quarter + 5, kind::USAGE, json!({"model": "haiku", "input": 100, "output": 20, "cache_read": 50, "cost": 1.0})), now);
        ledger.note(&session, &event(quarter + 9, kind::USAGE, json!({"model": "haiku", "input": 10, "output": 5, "reasoning": 2})), now);
        // A call that names no model is the session's.
        session.model = Some("sonnet".into());
        ledger.note(&session, &event(quarter + 9, kind::USAGE, json!({"input": 1})), now);
        // A running total adds its distance from where the session stands.
        session.cost_usd = 0.25;
        ledger.note(&session, &event(quarter, kind::COST, json!({"usd": 0.75})), now);
        ledger.note(&session, &event(quarter, kind::COST, json!({"usd": 0.125})), now);
        session.cost = 2.0;
        session.credits_nano = 500;
        ledger.note(&session, &event(4 * BUCKET_MS, kind::COST, json!({"premium_requests": 5, "credits_nano": 900})), now);
        // What is not spending, not an amount, or of no use is not counted.
        ledger.note(&session, &event(quarter, kind::USER, json!({"text": "hi", "input": 5})), now);
        ledger.note(&session, &event(quarter, kind::COST, json!({"usd": "much", "premium_requests": -3, "credits_nano": 1e30})), now);
        // A clock that is ahead, or before time began, is not followed there.
        ledger.note(&session, &event(i64::MAX, kind::USAGE, json!({"model": "x", "input": u64::MAX})), now);
        ledger.note(&session, &event(-50, kind::USAGE, json!({"model": "x\u{7}\n", "input": 3})), now);

        let mut entries = ledger.into_entries();
        entries.sort_by(|a, b| (a.0.bucket, &a.0.model).cmp(&(b.0.bucket, &b.0.model)));
        let key = |bucket, model: &str| Key { bucket, project_id: "prj_shop".into(), backend: "claude".into(), model: model.into() };
        let expected = [
            (key(0, "x"), Amount { calls: 1, input: 3, ..Default::default() }),
            (key(3, "haiku"), Amount { calls: 2, input: 110, output: 25, cache_read: 50, reasoning: 2, ..Default::default() }),
            (key(3, "sonnet"), Amount { calls: 1, input: 1, usd: 0.5, ..Default::default() }),
            (key(4, "sonnet"), Amount { premium: 3.0, credits_nano: 400, ..Default::default() }),
            (key(10, "x"), Amount { calls: 1, input: MAX_PER_EVENT, ..Default::default() }),
        ];
        assert_eq!(entries, expected);
        // Shepherd's own conversations have no project.
        let mut shepherd = crate::hub::tests::blank_session();
        shepherd.spec.model = Some("opus".into());
        let mut ledger = Ledger::default();
        ledger.note(&shepherd, &event(0, kind::USAGE, json!({"input": 1})), now);
        assert_eq!(ledger.into_entries()[0].0, Key { bucket: 0, project_id: String::new(), backend: String::new(), model: "opus".into() });
    }

    #[test]
    fn a_day_is_a_day_where_the_owner_is() {
        let at = |year, month, day, hour: i64, minute: i64| (days_from_civil(year, month, day) * DAY + hour * 3600 + minute * 60) * 1000;
        let spent = |moment: i64, usd: f64| {
            (Key { bucket: moment / BUCKET_MS, project_id: "p".into(), backend: "claude".into(), model: "m".into() }, Amount { usd, ..Default::default() })
        };
        let usd_by_day = |rows: &[Row]| -> Vec<(String, f64)> { rows.iter().map(|row| (row.day.clone(), row.amount.usd)).collect() };

        // UTC: a day is a day.
        let (first, starts) = day_starts(&Zone::utc(), at(2026, 12, 2, 15, 0), 3);
        assert_eq!((day_name(first), starts.len()), ("2026-11-30".into(), 4));
        assert_eq!(starts[0], at(2026, 11, 30, 0, 0));
        let entries = vec![
            spent(at(2026, 11, 29, 23, 45), 9.0), // before the first day
            spent(at(2026, 11, 30, 0, 0), 1.0),
            spent(at(2026, 11, 30, 23, 45), 2.0),
            spent(at(2026, 12, 2, 14, 45), 4.0),
            spent(at(2026, 12, 9, 0, 0), 8.0), // a clock that was ahead
        ];
        assert_eq!(usd_by_day(&by_day(entries, first, &starts)), [("2026-11-30".into(), 3.0), ("2026-12-02".into(), 12.0)]);

        // Zones that this machine has data for; a server without them keeps UTC.
        let (Ok(brussels), Ok(kathmandu)) = (Zone::load("Europe/Brussels"), Zone::load("Asia/Kathmandu")) else { return };
        // Brussels in summer is two hours ahead: the day starts at 22:00 UTC.
        let (first, starts) = day_starts(&brussels, at(2026, 7, 1, 22, 30), 2);
        assert_eq!((day_name(first), starts[0], starts[1]), ("2026-07-01".into(), at(2026, 6, 30, 22, 0), at(2026, 7, 1, 22, 0)));
        let entries = vec![
            spent(at(2026, 6, 30, 21, 45), 9.0),
            spent(at(2026, 6, 30, 22, 0), 1.0),
            spent(at(2026, 7, 1, 21, 45), 2.0),
            spent(at(2026, 7, 1, 22, 0), 4.0),
        ];
        assert_eq!(usd_by_day(&by_day(entries, first, &starts)), [("2026-07-01".into(), 3.0), ("2026-07-02".into(), 4.0)]);
        // The day the clocks go back has 25 hours, and is one day.
        let (_, starts) = day_starts(&brussels, at(2026, 10, 25, 12, 0), 1);
        assert_eq!(starts[1] - starts[0], 25 * 3600 * 1000);
        // Nepal is five and three quarters of an hour ahead: a quarter of an hour is the unit.
        let (first, starts) = day_starts(&kathmandu, at(2026, 3, 1, 0, 0), 1);
        assert_eq!((day_name(first), starts[0]), ("2026-03-01".into(), at(2026, 2, 28, 18, 15)));
        let entries = vec![spent(at(2026, 2, 28, 18, 0), 9.0), spent(at(2026, 2, 28, 18, 15), 1.0)];
        assert_eq!(usd_by_day(&by_day(entries, first, &starts)), [("2026-03-01".into(), 1.0)]);
    }

    #[test]
    fn totals_of_a_session_are_only_what_is_an_amount() {
        let totals = Totals::of(&json!({"premium_requests": 2.5, "credits_nano": 700, "usd": 0.25}));
        assert_eq!((totals.premium, totals.credits_nano, totals.usd), (2.5, 700, 0.25));
        let totals = Totals::of(&json!({"premium_requests": f64::MAX, "credits_nano": -1, "usd": "x"}));
        assert_eq!((totals.premium, totals.credits_nano, totals.usd), (0.0, 0, 0.0));
    }
}
