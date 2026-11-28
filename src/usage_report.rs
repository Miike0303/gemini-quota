//! Aggregates Antigravity generations and quota snapshots into the numbers
//! the "Uso" view shows: totals per period, per model, per quota window, and
//! how much estimated API cost one full quota absorbs.
//!
//! Every cost here is an estimate (tokens x public API price, see `pricing`).

use crate::antigravity_usage::{AccountTimeline, Generation};
use crate::models::{FULL_QUOTA_PCT, SAME_WINDOW_SECS};
use crate::monitor_log::{MonitorAlert, MONITOR_SUFFIX};
use crate::pricing::{estimate_cost_usd, price_for};
use crate::quota_history::QuotaSnapshot;
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveTime, TimeZone, Utc};
use std::collections::HashMap;

/// A window must have used at least this much quota before its cost is
/// extrapolated to a full quota; smaller samples are mostly rounding noise.
pub const MIN_PCT_FOR_CAPACITY: f32 = 10.0;

/// Snapshots whose reset times differ by less than this belong to one window.
const SAME_WINDOW_TOLERANCE_SECS: i64 = SAME_WINDOW_SECS;

/// A quota counts as used up once less than this percentage remains. Google
/// often stops just above zero (0.36 %, 0.06 % in the recorded history).
pub const EXHAUSTED_BELOW_PCT: f32 = 1.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenTotals {
    pub calls: u64,
    pub input_uncached: u64,
    pub cached_input: u64,
    /// Includes thinking tokens.
    pub output: u64,
    pub thinking: u64,
    pub cost_usd: f64,
    /// Calls whose model has no known price (their cost is not included).
    pub unpriced_calls: u64,
}

impl TokenTotals {
    fn add(&mut self, gen: &Generation) {
        self.calls += 1;
        self.input_uncached += gen.input_uncached;
        self.cached_input += gen.cached_input;
        self.output += gen.output;
        self.thinking += gen.thinking;
        match price_for(&gen.model, gen.at) {
            Some((_, price)) => {
                self.cost_usd += estimate_cost_usd(&price, gen.input_uncached, gen.cached_input, gen.output)
            }
            None => self.unpriced_calls += 1,
        }
    }

    pub fn input_total(&self) -> u64 {
        self.input_uncached + self.cached_input
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeriodTotals {
    /// i18n key of the period name; translate it when drawing.
    pub label_key: &'static str,
    pub totals: TokenTotals,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelTotals {
    /// Price-table name when known, otherwise the raw model id.
    pub model: String,
    pub totals: TokenTotals,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    pub account: String,
    /// gemini-5h, gemini-weekly, 3p-5h or 3p-weekly.
    pub bucket: String,
    pub start: DateTime<Utc>,
    /// Reset time reported by Google.
    pub end: DateTime<Utc>,
    pub consumed_pct: f32,
    /// Calls attributed to this account and model group inside the window.
    pub totals: TokenTotals,
    /// The account timeline covered the whole window (up to now) without gaps,
    /// so every call inside it could be attributed. Only such windows are
    /// extrapolated to a full quota.
    pub fully_tracked: bool,
    /// Time from the window's start until the first sync that saw less than
    /// `EXHAUSTED_BELOW_PCT` remaining. Only set when the app was running from
    /// the start, so that sync came on time (within one sync interval).
    pub exhausted_after: Option<Duration>,
}

/// How long the quota of one bucket lasted across the measured windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DurationStats {
    pub average: Duration,
    pub shortest: Duration,
    pub longest: Duration,
    pub windows: usize,
}

impl QuotaWindow {
    /// Less than `EXHAUSTED_BELOW_PCT` of the quota was left at some point.
    pub fn is_exhausted(&self) -> bool {
        self.consumed_pct > 100.0 - EXHAUSTED_BELOW_PCT
    }

    /// Estimated API cost of a full (100%) quota, extrapolated from this window.
    pub fn cost_per_full_quota(&self) -> Option<f64> {
        (self.fully_tracked && self.consumed_pct >= MIN_PCT_FOR_CAPACITY && self.totals.calls > 0)
            .then(|| self.totals.cost_usd * 100.0 / f64::from(self.consumed_pct))
    }

    /// Tokens (input with cache + output) of a full (100%) quota, extrapolated
    /// from this window under the same conditions as `cost_per_full_quota`.
    pub fn tokens_per_full_quota(&self) -> Option<u64> {
        self.cost_per_full_quota()?;
        let tokens = (self.totals.input_total() + self.totals.output) as f64;
        Some((tokens * 100.0 / f64::from(self.consumed_pct)).round() as u64)
    }

    pub fn is_current(&self, now: DateTime<Utc>) -> bool {
        self.end > now
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccountTotals {
    /// `None` collects the calls made while no account was being recorded.
    pub account: Option<String>,
    /// Same order as `UsageReport::periods`.
    pub periods: Vec<TokenTotals>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageReport {
    pub generated_at: Option<DateTime<Utc>>,
    /// Last 5 h, today, last 7 days, this month.
    pub periods: Vec<PeriodTotals>,
    /// The same periods split by the Antigravity account that made each call:
    /// highest monthly cost first, unattributed calls last.
    pub accounts: Vec<AccountTotals>,
    /// Current calendar month, highest estimated cost first.
    pub models_month: Vec<ModelTotals>,
    /// Newest window end first.
    pub windows: Vec<QuotaWindow>,
    /// Calls this month made before the account timeline started.
    pub unattributed_calls_month: u64,
    pub tracking_since: Option<DateTime<Utc>>,
    /// Conversation databases the last scan could not read (retried next scan).
    pub unreadable_dbs: usize,
    /// Set while Antigravity's cheap safety pre-filter keeps failing.
    pub monitor_alert: Option<MonitorAlert>,
}

impl UsageReport {
    /// Sum of the quota used in every account's current window of `bucket`,
    /// in units of one full quota (1.0 = one account's whole quota).
    pub fn current_quotas_used(&self, bucket: &str, now: DateTime<Utc>) -> f32 {
        self.windows
            .iter()
            .filter(|w| w.bucket == bucket && w.is_current(now))
            .map(|w| w.consumed_pct / 100.0)
            .sum()
    }

    /// Median estimated API cost of one full quota of `bucket`, over the
    /// windows with enough usage to extrapolate.
    pub fn median_cost_per_full_quota(&self, bucket: &str) -> Option<f64> {
        let mut costs: Vec<f64> = self
            .windows
            .iter()
            .filter(|w| w.bucket == bucket)
            .filter_map(QuotaWindow::cost_per_full_quota)
            .collect();
        if costs.is_empty() {
            return None;
        }
        costs.sort_by(f64::total_cmp);
        let mid = costs.len() / 2;
        Some(if costs.len() % 2 == 0 { (costs[mid - 1] + costs[mid]) / 2.0 } else { costs[mid] })
    }

    /// How long the quota of `bucket` lasted, over the windows whose run-out
    /// moment was measured.
    pub fn time_to_exhaust(&self, bucket: &str) -> Option<DurationStats> {
        let times: Vec<Duration> =
            self.windows.iter().filter(|w| w.bucket == bucket).filter_map(|w| w.exhausted_after).collect();
        let shortest = *times.iter().min()?;
        let longest = *times.iter().max()?;
        let total: i64 = times.iter().map(Duration::num_seconds).sum();
        Some(DurationStats {
            average: Duration::seconds(total / times.len() as i64),
            shortest,
            longest,
            windows: times.len(),
        })
    }
}

fn window_length(bucket: &str) -> Duration {
    if bucket.ends_with("weekly") {
        Duration::days(7)
    } else {
        Duration::hours(5)
    }
}

fn is_gemini_model(model: &str) -> bool {
    model.to_lowercase().starts_with("gemini")
}

fn bucket_matches_model(bucket: &str, model: &str) -> bool {
    bucket.starts_with("gemini") == is_gemini_model(model)
}

/// One quota window as the snapshots describe it, before calls are attributed.
struct RawWindow {
    account: String,
    bucket: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    consumed_pct: f32,
    /// First snapshot with less than `EXHAUSTED_BELOW_PCT` remaining.
    exhausted_at: Option<DateTime<Utc>>,
}

/// Snapshots sharing one reset time.
struct SnapshotGroup {
    reset_at: DateTime<Utc>,
    min_pct: f32,
    exhausted_at: Option<DateTime<Utc>>,
    last_at: DateTime<Utc>,
}

/// Groups snapshots into quota windows. A window starts when the bucket first
/// drops below 100% (that is when Google fixes its reset time), so the quota
/// used in it is 100 minus the lowest remaining value recorded. When Google
/// resets a bucket early, the window is closed at the first sync that saw the
/// bucket full again (a snapshot with no reset time), or at the start of the
/// next window when no sync saw it full, so windows never overlap and a reset
/// bucket nobody has used since has no current window.
fn quota_windows(snapshots: &[QuotaSnapshot]) -> Vec<RawWindow> {
    let mut by_bucket: HashMap<(&str, &str), Vec<&QuotaSnapshot>> = HashMap::new();
    let mut full_at: HashMap<(&str, &str), Vec<DateTime<Utc>>> = HashMap::new();
    for snap in snapshots {
        let key = (snap.account.as_str(), snap.bucket.as_str());
        match snap.reset_at {
            Some(_) => by_bucket.entry(key).or_default().push(snap),
            // A lagging replica can report no reset time without being full.
            None if snap.remaining_pct >= FULL_QUOTA_PCT => full_at.entry(key).or_default().push(snap.at),
            None => {}
        }
    }

    let mut windows = Vec::new();
    for (key @ (account, bucket), mut snaps) in by_bucket {
        let full_at = full_at.get(&key).map(Vec::as_slice).unwrap_or_default();
        snaps.sort_by_key(|s| s.reset_at);
        let mut groups: Vec<SnapshotGroup> = Vec::new();
        for snap in snaps {
            let Some(reset_at) = snap.reset_at else { continue };
            let exhausted_at = (snap.remaining_pct < EXHAUSTED_BELOW_PCT).then_some(snap.at);
            match groups.last_mut() {
                Some(g) if (reset_at - g.reset_at).num_seconds().abs() < SAME_WINDOW_TOLERANCE_SECS => {
                    g.reset_at = g.reset_at.max(reset_at);
                    g.min_pct = g.min_pct.min(snap.remaining_pct);
                    g.exhausted_at = g.exhausted_at.into_iter().chain(exhausted_at).min();
                    g.last_at = g.last_at.max(snap.at);
                }
                _ => groups.push(SnapshotGroup {
                    reset_at,
                    min_pct: snap.remaining_pct,
                    exhausted_at,
                    last_at: snap.at,
                }),
            }
        }
        let length = window_length(bucket);
        for (i, g) in groups.iter().enumerate() {
            let next_start = groups.get(i + 1).map(|next| next.reset_at - length);
            let seen_full = full_at.iter().copied().filter(|&at| at > g.last_at).min();
            let end = [next_start, seen_full].into_iter().flatten().fold(g.reset_at, DateTime::min);
            windows.push(RawWindow {
                account: account.to_string(),
                bucket: bucket.to_string(),
                start: g.reset_at - length,
                end,
                consumed_pct: 100.0 - g.min_pct,
                exhausted_at: g.exhausted_at,
            });
        }
    }
    windows
}

fn local_midnight(at: DateTime<Utc>, offset: FixedOffset) -> DateTime<Utc> {
    let local = at.with_timezone(&offset).date_naive().and_time(NaiveTime::MIN);
    offset.from_local_datetime(&local).single().map_or(at, |d| d.with_timezone(&Utc))
}

fn local_month_start(at: DateTime<Utc>, offset: FixedOffset) -> DateTime<Utc> {
    let date = at.with_timezone(&offset).date_naive();
    let first = date.with_day(1).unwrap_or(date).and_time(NaiveTime::MIN);
    offset.from_local_datetime(&first).single().map_or(at, |d| d.with_timezone(&Utc))
}

/// Builds the report for `now`. `offset` is the local UTC offset used for
/// today and this month.
pub fn build_report(
    generations: &[Generation],
    timeline: &AccountTimeline,
    snapshots: &[QuotaSnapshot],
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> UsageReport {
    let month_start = local_month_start(now, offset);
    let period_starts: [(&'static str, DateTime<Utc>); 4] = [
        ("period.last_5h", now - Duration::hours(5)),
        ("period.today", local_midnight(now, offset)),
        ("period.last_7d", now - Duration::days(7)),
        ("period.month", month_start),
    ];
    let mut periods: Vec<PeriodTotals> = period_starts
        .iter()
        .map(|(label_key, _)| PeriodTotals { label_key, totals: TokenTotals::default() })
        .collect();
    let mut models: HashMap<String, TokenTotals> = HashMap::new();
    let mut by_account: HashMap<Option<&str>, Vec<TokenTotals>> = HashMap::new();
    let mut unattributed_calls_month = 0;

    for gen in generations.iter().filter(|g| g.at <= now) {
        let account = timeline.account_at(gen.at);
        for (i, (period, (_, start))) in periods.iter_mut().zip(period_starts.iter()).enumerate() {
            if gen.at >= *start {
                period.totals.add(gen);
                by_account
                    .entry(account)
                    .or_insert_with(|| vec![TokenTotals::default(); period_starts.len()])[i]
                    .add(gen);
            }
        }
        if gen.at >= month_start {
            let mut name = price_for(&gen.model, gen.at).map_or_else(|| gen.model.clone(), |(n, _)| n.to_string());
            // Safety-monitor calls stay apart from the agent's own calls.
            if gen.model.ends_with(MONITOR_SUFFIX) && !name.ends_with(MONITOR_SUFFIX) {
                name.push_str(MONITOR_SUFFIX);
            }
            models.entry(name).or_default().add(gen);
            if timeline.account_at(gen.at).is_none() {
                unattributed_calls_month += 1;
            }
        }
    }

    let mut models_month: Vec<ModelTotals> =
        models.into_iter().map(|(model, totals)| ModelTotals { model, totals }).collect();
    models_month.sort_by(|a, b| b.totals.cost_usd.total_cmp(&a.totals.cost_usd).then_with(|| a.model.cmp(&b.model)));

    let month_idx = period_starts.len() - 1;
    let mut accounts: Vec<AccountTotals> = by_account
        .into_iter()
        .map(|(account, periods)| AccountTotals { account: account.map(str::to_string), periods })
        .collect();
    accounts.sort_by(|a, b| {
        a.account
            .is_none()
            .cmp(&b.account.is_none())
            .then_with(|| b.periods[month_idx].cost_usd.total_cmp(&a.periods[month_idx].cost_usd))
            .then_with(|| a.account.cmp(&b.account))
    });

    let mut windows: Vec<QuotaWindow> = quota_windows(snapshots)
        .into_iter()
        .map(|RawWindow { account, bucket, start, end, consumed_pct, exhausted_at }| {
            let mut totals = TokenTotals::default();
            for gen in generations.iter().filter(|g| g.at >= start && g.at < end && g.at <= now) {
                if bucket_matches_model(&bucket, &gen.model) && timeline.account_at(gen.at) == Some(account.as_str()) {
                    totals.add(gen);
                }
            }
            let fully_tracked = timeline.covers(start, end.min(now));
            // The app syncs only while it runs: after a gap, the first sync would
            // report the run-out late, so the time counts only without gaps.
            let exhausted_after = exhausted_at.filter(|&at| timeline.covers(start, at)).map(|at| at - start);
            QuotaWindow {
                account,
                bucket,
                start,
                end,
                consumed_pct: consumed_pct.max(0.0),
                totals,
                fully_tracked,
                exhausted_after,
            }
        })
        .collect();
    windows.sort_by(|a, b| b.end.cmp(&a.end).then_with(|| a.account.cmp(&b.account)).then_with(|| a.bucket.cmp(&b.bucket)));

    UsageReport {
        generated_at: Some(now),
        periods,
        accounts,
        models_month,
        windows,
        unattributed_calls_month,
        tracking_since: timeline.first_observation(),
        unreadable_dbs: 0,
        monitor_alert: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn t(day: u32, hour: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, day, hour, min, 0).unwrap()
    }

    fn gen(id: &str, at: DateTime<Utc>, model: &str, input: u64, cached: u64, output: u64) -> Generation {
        Generation {
            id: id.into(),
            at,
            model: model.into(),
            input_uncached: input,
            cached_input: cached,
            output,
            thinking: output / 2,
        }
    }

    fn snap(account: &str, bucket: &str, at: DateTime<Utc>, pct: f32, reset_at: Option<DateTime<Utc>>) -> QuotaSnapshot {
        QuotaSnapshot { at, account: account.into(), bucket: bucket.into(), remaining_pct: pct, reset_at }
    }

    /// Timeline where the app ran from each change until the next one (or
    /// `until`), with heartbeats like the real worker writes.
    fn timeline(name: &str, changes: &[(&str, DateTime<Utc>)], until: DateTime<Utc>) -> (AccountTimeline, PathBuf) {
        let path = std::env::temp_dir().join(format!("gemini-quota-report-{}-{}.jsonl", name, std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut tl = AccountTimeline::open(path.clone());
        for (i, (account, from)) in changes.iter().enumerate() {
            let to = changes.get(i + 1).map_or(until, |(_, next)| *next);
            let mut at = *from;
            while at < to {
                tl.observe(account, at).unwrap();
                at += Duration::minutes(5);
            }
        }
        (tl, path)
    }

    /// UTC-6 (Mexico City).
    fn mx() -> FixedOffset {
        FixedOffset::west_opt(6 * 3600).unwrap()
    }

    #[test]
    fn totals_per_period_use_local_day_and_month() {
        let (tl, path) = timeline("periods", &[], t(24, 18, 0));
        let now = t(24, 18, 0); // 12:00 local
        let gens = [
            gen("a", t(24, 17, 0), "gemini-4-neon", 1_000_000, 0, 0), // 1 h ago: all periods
            gen("b", t(24, 7, 0), "gemini-4-neon", 0, 0, 1_000_000),  // 01:00 local today
            gen("c", t(24, 5, 0), "gemini-4-neon", 0, 1_000_000, 0),  // 23:00 local yesterday
            gen("d", t(1, 3, 0), "gemini-4-neon", 1, 0, 0),           // Oct 31 local
            gen("e", t(24, 19, 0), "gemini-4-neon", 5, 0, 0),         // future: ignored
        ];
        let report = build_report(&gens, &tl, &[], now, mx());
        let calls: Vec<(&str, u64)> = report.periods.iter().map(|p| (p.label_key, p.totals.calls)).collect();
        assert_eq!(calls, [("period.last_5h", 1), ("period.today", 2), ("period.last_7d", 3), ("period.month", 3)]);
        // Neon: 1M input = 3.00, 1M output = 15.00, 1M cached = 0.15.
        assert!((report.periods[2].totals.cost_usd - 18.15).abs() < 1e-9);
        assert_eq!(report.periods[2].totals.input_total(), 2_000_000);
        assert_eq!(report.unattributed_calls_month, 3);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn totals_are_split_per_account_with_unattributed_calls_last() {
        // Recording: a from 09:00, b from 12:00 until 13:00; nothing before 09:00.
        let (tl, path) = timeline("accounts", &[("a@x.com", t(24, 9, 0)), ("b@x.com", t(24, 12, 0))], t(24, 13, 0));
        let now = t(24, 13, 0);
        let gens = [
            gen("1", t(24, 9, 30), "gemini-4-neon", 1_000_000, 0, 0), // a: 3.00
            gen("2", t(24, 12, 30), "gemini-4-neon", 0, 0, 1_000_000), // b: 15.00
            gen("3", t(24, 12, 45), "gemini-4-neon", 1_000_000, 0, 0), // b: 3.00
            gen("4", t(24, 8, 0), "gemini-4-neon", 1_000_000, 0, 0),  // nobody recording
        ];
        let report = build_report(&gens, &tl, &[], now, mx());

        let rows: Vec<(Option<&str>, u64, f64)> = report
            .accounts
            .iter()
            .map(|a| (a.account.as_deref(), a.periods[3].calls, a.periods[3].cost_usd))
            .collect();
        assert_eq!(rows, [(Some("b@x.com"), 2, 18.0), (Some("a@x.com"), 1, 3.0), (None, 1, 3.0)]);
        // The last 5 h (08:00..13:00 is 5 h exactly) keeps per-account splits too.
        assert_eq!(report.accounts[1].periods[0].calls, 1);
        let total: u64 = report.accounts.iter().map(|a| a.periods[3].calls).sum();
        assert_eq!(total, report.periods[3].totals.calls);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn models_are_named_by_price_table_and_unknown_models_are_flagged() {
        let (tl, path) = timeline("models", &[], t(24, 18, 0));
        let now = t(24, 18, 0);
        let gens = [
            gen("a", t(24, 10, 0), "gemini-4-neon", 1_000_000, 0, 0),
            gen("b", t(24, 11, 0), "claude-opus-5-5-medium", 0, 0, 1_000_000),
            gen("c", t(24, 12, 0), "mystery-model", 10, 0, 10),
        ];
        let report = build_report(&gens, &tl, &[], now, mx());
        let names: Vec<&str> = report.models_month.iter().map(|m| m.model.as_str()).collect();
        assert_eq!(names, ["Claude Opus 5.5", "Gemini 4 Neon", "mystery-model"]);
        assert_eq!(report.models_month[2].totals.unpriced_calls, 1);
        assert_eq!(report.periods[3].totals.unpriced_calls, 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn quota_window_consumption_tokens_and_capacity() {
        let (tl, path) = timeline("windows", &[("a@x.com", t(24, 9, 0)), ("b@x.com", t(24, 12, 0))], t(24, 13, 0));
        let now = t(24, 13, 0);
        let end = t(24, 15, 0); // 5 h window 10:00..15:00
        let snaps = [
            snap("a@x.com", "gemini-5h", t(24, 10, 30), 100.0, None),
            snap("a@x.com", "gemini-5h", t(24, 11, 0), 80.0, Some(end)),
            snap("a@x.com", "gemini-5h", t(24, 11, 30), 75.0, Some(end + Duration::seconds(30))),
            snap("a@x.com", "gemini-weekly", t(24, 11, 30), 95.0, Some(t(30, 10, 0))),
        ];
        let gens = [
            gen("1", t(24, 10, 15), "gemini-4-neon", 1_000_000, 0, 0), // a, in window: 3.00
            gen("2", t(24, 11, 15), "claude-opus-5-5-medium", 1_000_000, 0, 0), // a, other group
            gen("3", t(24, 12, 15), "gemini-4-neon", 1_000_000, 0, 0), // b, not a's
            gen("4", t(24, 9, 30), "gemini-4-neon", 1_000_000, 0, 0),  // a, before window
        ];
        let report = build_report(&gens, &tl, &snaps, now, mx());

        let five_h: Vec<&QuotaWindow> = report.windows.iter().filter(|w| w.bucket == "gemini-5h").collect();
        assert_eq!(five_h.len(), 1);
        let w = five_h[0];
        let merged_end = end + Duration::seconds(30);
        assert_eq!((w.account.as_str(), w.start, w.end), ("a@x.com", merged_end - Duration::hours(5), merged_end));
        assert!((w.consumed_pct - 25.0).abs() < 1e-4);
        assert_eq!(w.totals.calls, 1);
        assert!((w.cost_per_full_quota().unwrap() - 12.0).abs() < 1e-9);
        assert_eq!(w.tokens_per_full_quota(), Some(4_000_000));
        assert!(w.is_current(now));

        assert!((report.current_quotas_used("gemini-5h", now) - 0.25).abs() < 1e-6);
        assert!((report.current_quotas_used("gemini-weekly", now) - 0.05).abs() < 1e-6);
        // The weekly window used 5% (< MIN_PCT_FOR_CAPACITY): no extrapolation.
        assert_eq!(report.median_cost_per_full_quota("gemini-weekly"), None);
        assert_eq!(report.median_cost_per_full_quota("gemini-5h"), Some(12.0));
        assert_eq!(report.tracking_since, Some(t(24, 9, 0)));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn early_reset_closes_the_previous_window() {
        let (tl, path) = timeline("early_reset", &[("a@x.com", t(24, 9, 0))], t(24, 14, 0));
        let now = t(24, 14, 0);
        let old_end = t(24, 15, 0); // nominal window 10:00..15:00
        let new_end = t(24, 17, 30); // Google reset early; first use after it at 12:30
        // No 100% snapshot in between: the app did not sync while the bucket was full.
        let snaps = [
            snap("a@x.com", "gemini-5h", t(24, 10, 30), 40.0, Some(old_end)),
            snap("a@x.com", "gemini-5h", t(24, 13, 0), 70.0, Some(new_end)),
        ];
        let gens = [
            gen("1", t(24, 10, 15), "gemini-4-neon", 1_000_000, 0, 0), // old window
            gen("2", t(24, 13, 0), "gemini-4-neon", 1_000_000, 0, 0),  // new window only
        ];
        let report = build_report(&gens, &tl, &snaps, now, mx());

        let w: Vec<_> = report
            .windows
            .iter()
            .map(|w| (w.start, w.end, w.consumed_pct, w.totals.calls, w.is_current(now)))
            .collect();
        assert_eq!(
            w,
            [
                (t(24, 12, 30), new_end, 30.0, 1, true),
                (t(24, 10, 0), t(24, 12, 30), 60.0, 1, false),
            ]
        );
        assert!((report.current_quotas_used("gemini-5h", now) - 0.30).abs() < 1e-6);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn full_quota_snapshot_closes_a_window_reset_early() {
        let (tl, path) = timeline("full_reset", &[("a@x.com", t(24, 9, 0))], t(24, 14, 0));
        let now = t(24, 14, 0);
        let snaps = [
            // Week 21..28 at 75 % used; Google resets everything at noon and the
            // account is not used again, so no new window starts.
            snap("a@x.com", "gemini-weekly", t(24, 10, 0), 25.0, Some(t(28, 10, 0))),
            snap("a@x.com", "gemini-weekly", t(24, 12, 0), 100.0, None),
            // A window that simply expired keeps its own end.
            snap("a@x.com", "gemini-5h", t(24, 8, 30), 0.0, Some(t(24, 9, 0))),
            snap("a@x.com", "gemini-5h", t(24, 9, 3), 100.0, None),
        ];
        let report = build_report(&[], &tl, &snaps, now, mx());

        let w: Vec<_> = report
            .windows
            .iter()
            .map(|w| (w.bucket.as_str(), w.start, w.end, w.consumed_pct, w.is_current(now)))
            .collect();
        assert_eq!(
            w,
            [
                ("gemini-weekly", t(21, 10, 0), t(24, 12, 0), 75.0, false),
                ("gemini-5h", t(24, 4, 0), t(24, 9, 0), 100.0, false),
            ]
        );
        assert_eq!(report.current_quotas_used("gemini-weekly", now), 0.0);
        let _ = std::fs::remove_file(path);
    }

    fn window_ends(snaps: &[QuotaSnapshot]) -> Vec<(String, String, DateTime<Utc>, DateTime<Utc>)> {
        let mut w: Vec<_> = quota_windows(snaps).into_iter().map(|w| (w.account, w.bucket, w.start, w.end)).collect();
        w.sort();
        w
    }

    #[test]
    fn a_full_snapshot_only_closes_its_own_bucket() {
        let snaps = [
            // a: weekly reset early, seen full at 12:00, idle after.
            snap("a", "gemini-weekly", t(24, 10, 0), 25.0, Some(t(28, 10, 0))),
            snap("a", "gemini-weekly", t(24, 12, 0), 100.0, None),
            // a: 5 h still running; a's weekly full snapshot must not close it.
            snap("a", "gemini-5h", t(24, 11, 0), 60.0, Some(t(24, 15, 0))),
            // b: weekly still running; a's full snapshot must not close it.
            snap("b", "gemini-weekly", t(24, 10, 0), 50.0, Some(t(29, 10, 0))),
            // b: 5 h expired naturally, full seen after its end.
            snap("b", "gemini-5h", t(24, 8, 0), 10.0, Some(t(24, 9, 0))),
            snap("b", "gemini-5h", t(24, 9, 5), 100.0, None),
        ];
        assert_eq!(
            window_ends(&snaps),
            [
                ("a".into(), "gemini-5h".into(), t(24, 10, 0), t(24, 15, 0)),
                ("a".into(), "gemini-weekly".into(), t(21, 10, 0), t(24, 12, 0)),
                ("b".into(), "gemini-5h".into(), t(24, 4, 0), t(24, 9, 0)),
                ("b".into(), "gemini-weekly".into(), t(22, 10, 0), t(29, 10, 0)),
            ]
        );
    }

    #[test]
    fn a_full_reading_inside_a_window_does_not_close_it() {
        // A transient 100 % with no reset time, then the same reset time again.
        let snaps = [
            snap("a", "gemini-weekly", t(24, 10, 0), 70.0, Some(t(28, 10, 0))),
            snap("a", "gemini-weekly", t(24, 11, 0), 100.0, None),
            snap("a", "gemini-weekly", t(24, 12, 0), 70.0, Some(t(28, 10, 0))),
        ];
        assert_eq!(window_ends(&snaps), [("a".into(), "gemini-weekly".into(), t(21, 10, 0), t(28, 10, 0))]);
    }

    #[test]
    fn a_lagging_reading_without_reset_time_does_not_close_a_window() {
        // A replica that has not seen the window yet: no reset time, but not full.
        let snaps = [
            snap("a", "gemini-weekly", t(24, 10, 0), 99.0, Some(t(30, 10, 0))),
            snap("a", "gemini-weekly", t(24, 10, 1), 99.98, None),
        ];
        assert_eq!(window_ends(&snaps), [("a".into(), "gemini-weekly".into(), t(23, 10, 0), t(30, 10, 0))]);
    }

    #[test]
    fn a_window_seen_full_then_used_again_ends_at_the_full_reading() {
        let snaps = [
            snap("a", "gemini-5h", t(24, 10, 30), 40.0, Some(t(24, 15, 0))),
            snap("a", "gemini-5h", t(24, 12, 0), 100.0, None),
            snap("a", "gemini-5h", t(24, 13, 0), 70.0, Some(t(24, 18, 0))),
        ];
        assert_eq!(
            window_ends(&snaps),
            [
                ("a".into(), "gemini-5h".into(), t(24, 10, 0), t(24, 12, 0)),
                ("a".into(), "gemini-5h".into(), t(24, 13, 0), t(24, 18, 0)),
            ]
        );
    }

    #[test]
    fn time_until_the_quota_runs_out() {
        // The app runs from 09:00; a window that started before that has no
        // reliable run-out time.
        let (tl, path) = timeline("exhaust", &[("a@x.com", t(24, 9, 0))], t(24, 22, 0));
        let now = t(24, 22, 0);
        let snaps = [
            snap("a@x.com", "gemini-5h", t(24, 9, 20), 0.0, Some(t(24, 9, 30))), // 04:30..09:30, app not running at start
            snap("a@x.com", "gemini-5h", t(24, 10, 30), 50.0, Some(t(24, 15, 0))), // 10:00..15:00
            snap("a@x.com", "gemini-5h", t(24, 12, 10), 0.36, Some(t(24, 15, 0))), // below 1 %: ran out
            snap("a@x.com", "gemini-5h", t(24, 12, 13), 0.0, Some(t(24, 15, 0))),
            snap("a@x.com", "gemini-5h", t(24, 16, 30), 40.0, Some(t(24, 21, 0))), // 16:00..21:00
            snap("a@x.com", "gemini-5h", t(24, 17, 0), 0.0, Some(t(24, 21, 0))),
            snap("a@x.com", "gemini-5h", t(24, 21, 30), 1.0, Some(t(25, 2, 0))), // 1 % left: not out
            snap("a@x.com", "gemini-weekly", t(24, 11, 0), 76.0, Some(t(30, 10, 0))),
        ];
        let report = build_report(&[], &tl, &snaps, now, mx());

        let five_h: Vec<_> = report
            .windows
            .iter()
            .filter(|w| w.bucket == "gemini-5h")
            .map(|w| (w.start, w.is_exhausted(), w.exhausted_after))
            .collect();
        assert_eq!(
            five_h,
            [
                (t(24, 21, 0), false, None),
                (t(24, 16, 0), true, Some(Duration::hours(1))),
                (t(24, 10, 0), true, Some(Duration::minutes(130))),
                (t(24, 4, 30), true, None),
            ]
        );
        assert_eq!(
            report.time_to_exhaust("gemini-5h"),
            Some(DurationStats {
                average: Duration::minutes(95),
                shortest: Duration::hours(1),
                longest: Duration::minutes(130),
                windows: 2,
            })
        );
        assert_eq!(report.time_to_exhaust("gemini-weekly"), None);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn windows_started_before_tracking_are_not_extrapolated() {
        // Tracking starts at 11:00, inside a 10:00..15:00 window.
        let (tl, path) = timeline("untracked", &[("a@x.com", t(24, 11, 0))], t(24, 13, 0));
        let snaps = [snap("a@x.com", "gemini-5h", t(24, 12, 0), 50.0, Some(t(24, 15, 0)))];
        let gens = [gen("1", t(24, 11, 30), "gemini-4-neon", 1_000_000, 0, 0)];
        let report = build_report(&gens, &tl, &snaps, t(24, 13, 0), mx());

        let w = &report.windows[0];
        assert!(!w.fully_tracked);
        assert_eq!(w.totals.calls, 1);
        assert_eq!(w.cost_per_full_quota(), None);
        assert_eq!(report.median_cost_per_full_quota("gemini-5h"), None);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_window_with_a_recording_gap_is_not_extrapolated() {
        // Recording 09:00-10:00, app closed, recording again from 11:00.
        let (mut tl, path) = timeline("gap", &[("a@x.com", t(24, 9, 0))], t(24, 10, 0));
        let mut at = t(24, 11, 0);
        while at <= t(24, 13, 0) {
            tl.observe("a@x.com", at).unwrap();
            at += Duration::minutes(5);
        }
        let snaps = [snap("a@x.com", "gemini-5h", t(24, 12, 0), 50.0, Some(t(24, 14, 30)))];
        let gens = [
            gen("1", t(24, 9, 45), "gemini-4-neon", 1_000_000, 0, 0),
            gen("2", t(24, 10, 30), "gemini-4-neon", 1_000_000, 0, 0), // during the gap
        ];
        let report = build_report(&gens, &tl, &snaps, t(24, 13, 0), mx());

        let w = &report.windows[0];
        assert!(!w.fully_tracked);
        assert_eq!(w.totals.calls, 1, "the gap call is not given to a@x.com");
        assert_eq!(w.cost_per_full_quota(), None);
        assert_eq!(report.unattributed_calls_month, 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_new_reset_time_starts_a_new_window() {
        let (tl, path) = timeline("newwindow", &[], t(24, 8, 0));
        let snaps = [
            snap("a@x.com", "gemini-5h", t(24, 1, 0), 40.0, Some(t(24, 5, 0))),
            snap("a@x.com", "gemini-5h", t(24, 6, 0), 90.0, Some(t(24, 11, 0))),
            snap("a@x.com", "gemini-5h", t(24, 7, 0), 70.0, Some(t(24, 11, 0))),
        ];
        let report = build_report(&[], &tl, &snaps, t(24, 8, 0), mx());
        let consumed: Vec<(DateTime<Utc>, f32)> = report.windows.iter().map(|w| (w.end, w.consumed_pct)).collect();
        assert_eq!(consumed, [(t(24, 11, 0), 30.0), (t(24, 5, 0), 60.0)]);
        assert!((report.current_quotas_used("gemini-5h", t(24, 8, 0)) - 0.3).abs() < 1e-6);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn median_cost_averages_the_middle_pair() {
        let window = |cost: f64, pct: f32| QuotaWindow {
            account: "a".into(),
            bucket: "gemini-weekly".into(),
            start: t(1, 0, 0),
            end: t(8, 0, 0),
            consumed_pct: pct,
            totals: TokenTotals { calls: 1, cost_usd: cost, ..TokenTotals::default() },
            fully_tracked: true,
            exhausted_after: None,
        };
        let report = UsageReport {
            windows: vec![window(10.0, 50.0), window(30.0, 50.0), window(1.0, 5.0)],
            ..UsageReport::default()
        };
        // 20 and 60 per full quota; the 5% window is excluded.
        assert_eq!(report.median_cost_per_full_quota("gemini-weekly"), Some(40.0));
    }
}
