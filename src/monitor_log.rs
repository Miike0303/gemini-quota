//! Antigravity's safety monitors, read from its language server log.
//!
//! On every agent step Antigravity runs LLM safety monitors on the
//! conversation. They are model calls, but they are not stored in the
//! conversation databases that [`crate::antigravity_usage`] reads, so their
//! quota use was invisible. Observed in `language_server.log` (2026-11-28):
//!
//! - `sir_flash_lite` is a cheap pre-filter on `MODEL_TIER_FLASH_LITE`;
//! - when it fails, Antigravity runs the heavier monitor "anyway"
//!   (`severe_internal_risks_agy` on `gemini-4-hydrogen-sonar`) with about
//!   300k characters of the conversation. In one 2 h stretch that happened
//!   1,591 times, about 110M tokens.
//!
//! Every heavy monitor call that got a response becomes a [`Generation`], so
//! the usage report prices it and assigns it to the account active at the
//! time. The log gives characters, not tokens: tokens are estimated as
//! characters / [`CHARS_PER_TOKEN`].

use crate::antigravity_usage::Generation;
use crate::i18n::tf;
use crate::jsonl;
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;

/// Characters per token used to estimate a monitor's input. An estimate.
pub const CHARS_PER_TOKEN: f64 = 4.0;
/// A heavy monitor answers with a short verdict (41 characters observed).
pub const MONITOR_OUTPUT_TOKENS: u64 = 20;
/// Appended to the model id of a monitor call, so the report lists it apart.
pub const MONITOR_SUFFIX: &str = " (monitor)";
/// The cheap pre-filter whose failure triggers the heavy monitors.
pub const CHEAP_MONITOR: &str = "sir_flash_lite";
/// The warning looks at this many recent minutes of the log.
pub const ALERT_WINDOW_MINS: i64 = 10;
/// Fewer failed pre-filter checks than this in the window are noise.
pub const ALERT_MIN_FAILURES: usize = 5;
/// Bytes compared to tell a rewritten log from one that kept growing.
const HEAD_LEN: usize = 128;

/// A heavy safety-monitor model call that got a response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorCall {
    pub id: String,
    pub at: DateTime<Utc>,
    pub monitor: String,
    pub model: String,
    /// Length of the conversation text sent to the model, in characters.
    pub trajectory_chars: u64,
}

impl MonitorCall {
    pub fn estimated_input_tokens(&self) -> u64 {
        (self.trajectory_chars as f64 / CHARS_PER_TOKEN).round() as u64
    }

    /// The call as a generation, so the usage report counts and prices it.
    pub fn to_generation(&self) -> Generation {
        Generation {
            id: self.id.clone(),
            at: self.at,
            model: format!("{}{MONITOR_SUFFIX}", self.model),
            input_uncached: self.estimated_input_tokens(),
            cached_input: 0,
            output: MONITOR_OUTPUT_TOKENS,
            thinking: 0,
        }
    }
}

/// One run of the cheap pre-filter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CheapCheck {
    pub at: DateTime<Utc>,
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MonitorEvent {
    Heavy(MonitorCall),
    Cheap(CheapCheck),
}

/// Warning shown while the cheap pre-filter keeps failing.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorAlert {
    pub failed_checks: usize,
    pub checks: usize,
    pub heavy_calls: usize,
    pub heavy_chars: u64,
}

impl MonitorAlert {
    fn estimated_tokens(&self) -> u64 {
        (self.heavy_chars as f64 / CHARS_PER_TOKEN).round() as u64
    }

    pub fn summary(&self) -> String {
        tf(
            "monitor.alert_summary",
            &[("calls", &self.heavy_calls.to_string()), ("mins", &ALERT_WINDOW_MINS.to_string())],
        )
    }

    pub fn details(&self) -> String {
        tf(
            "monitor.alert_details",
            &[
                ("monitor", CHEAP_MONITOR),
                ("failed", &self.failed_checks.to_string()),
                ("checks", &self.checks.to_string()),
                ("mins", &ALERT_WINDOW_MINS.to_string()),
                ("calls", &self.heavy_calls.to_string()),
                ("tokens", &crate::ui_kit::format_tokens(self.estimated_tokens())),
            ],
        )
    }
}

#[derive(Debug, Clone)]
struct PendingCall {
    at: DateTime<Utc>,
    monitor: String,
    model: String,
    chars: u64,
}

/// Turns log lines into monitor events. Monitors write several lines per
/// call; they are paired by the thread id glog prints on each line.
#[derive(Debug, Default)]
pub struct LineParser {
    trajectories: HashMap<String, (String, u64)>,
    calls: HashMap<String, PendingCall>,
}

impl LineParser {
    /// `now` and `offset` resolve the log's local, year-less timestamps.
    pub fn feed(&mut self, line: &str, now: DateTime<Utc>, offset: FixedOffset) -> Option<MonitorEvent> {
        let (at, thread, msg) = parse_header(line, now, offset)?;
        if let Some(rest) = msg.strip_prefix("LLM Monitor ") {
            let (monitor, event) = rest.split_once(": ")?;
            return self.monitor_line(at, thread, monitor, event);
        }
        if msg.starts_with("LLM_MONITOR_LLM_CALL_FAILED") {
            self.calls.remove(thread);
            return None;
        }
        let result = msg.strip_prefix("Monitor ")?.strip_prefix(CHEAP_MONITOR)?.strip_prefix(" FINISHED:")?;
        let failed = result.contains("reason=\"Failed");
        Some(MonitorEvent::Cheap(CheapCheck { at, failed }))
    }

    fn monitor_line(&mut self, at: DateTime<Utc>, thread: &str, monitor: &str, event: &str) -> Option<MonitorEvent> {
        if monitor == CHEAP_MONITOR {
            return None;
        }
        if let Some(len) = event.strip_prefix("Trajectory formatted, length: ") {
            let chars = len.trim().parse().ok()?;
            self.trajectories.insert(thread.to_string(), (monitor.to_string(), chars));
        } else if let Some(model) = event.strip_prefix("Calling LLM (model: ") {
            let model = model.trim_end().trim_end_matches(')').to_string();
            let chars = match self.trajectories.remove(thread) {
                Some((m, chars)) if m == monitor => chars,
                _ => 0,
            };
            let monitor = monitor.to_string();
            self.calls.insert(thread.to_string(), PendingCall { at, monitor, model, chars });
        } else if event.starts_with("LLM response received") {
            let call = self.calls.remove(thread).filter(|c| c.monitor == monitor)?;
            return Some(MonitorEvent::Heavy(MonitorCall {
                id: format!("monitor:{}:{thread}", call.at.timestamp_micros()),
                at: call.at,
                monitor: call.monitor,
                model: call.model,
                trajectory_chars: call.chars,
            }));
        }
        None
    }
}

/// Splits a glog line (`I1128 01:50:18.342594 1504966 file.go:636] msg`, in
/// local time and without the year, possibly after a prefix) into its UTC
/// time, thread id and message.
fn parse_header(line: &str, now: DateTime<Utc>, offset: FixedOffset) -> Option<(DateTime<Utc>, &str, &str)> {
    let (header, msg) = line.split_once("] ")?;
    let mut tokens = header.split_whitespace().rev();
    let _source = tokens.next()?;
    let thread = tokens.next()?;
    let time = tokens.next()?;
    let level_date = tokens.next()?;
    let mut chars = level_date.chars();
    if !matches!(chars.next()?, 'I' | 'W' | 'E' | 'F') {
        return None;
    }
    let mmdd = chars.as_str();
    if mmdd.len() != 4 || !thread.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let month: u32 = mmdd[..2].parse().ok()?;
    let day: u32 = mmdd[2..].parse().ok()?;
    let today = now.with_timezone(&offset);
    let year = if month > today.month() { today.year() - 1 } else { today.year() };
    let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_time(NaiveTime::parse_from_str(time, "%H:%M:%S%.f").ok()?);
    let at = offset.from_local_datetime(&naive).single()?.with_timezone(&Utc);
    Some((at, thread, msg))
}

/// Reads the log incrementally and keeps every heavy call in a local store,
/// because Antigravity rewrites the log each time its language server starts.
pub struct MonitorLogScanner {
    log_path: PathBuf,
    store_path: PathBuf,
    offset: u64,
    head: Vec<u8>,
    parser: LineParser,
    calls: Vec<MonitorCall>,
    known: HashSet<String>,
    checks: Vec<CheapCheck>,
}

impl MonitorLogScanner {
    pub fn default_log_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Antigravity")
            .join("logs")
            .join("language_server.log")
    }

    pub fn default_store_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("GeminiQuota")
            .join("monitor_calls.jsonl")
    }

    pub fn new(log_path: PathBuf, store_path: PathBuf) -> Self {
        let calls: Vec<MonitorCall> = jsonl::read_all(&store_path);
        let known = calls.iter().map(|c| c.id.clone()).collect();
        Self {
            log_path,
            store_path,
            offset: 0,
            head: Vec::new(),
            parser: LineParser::default(),
            calls,
            known,
            checks: Vec::new(),
        }
    }

    /// Reads what the log gained since the last scan. Returns how many new
    /// heavy calls were stored. A missing log (Antigravity never started) is
    /// not an error.
    pub fn scan(&mut self, now: DateTime<Utc>, offset: FixedOffset) -> io::Result<usize> {
        let mut file = match fs::File::open(&self.log_path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err),
        };
        let len = file.metadata()?.len();
        let mut head = vec![0; HEAD_LEN.min(len as usize)];
        file.read_exact(&mut head)?;
        let same_file = len >= self.offset && head.starts_with(&self.head[..self.head.len().min(head.len())]);
        if !same_file || self.head.is_empty() {
            // First read, or Antigravity rewrote the log: start over.
            self.offset = 0;
            self.parser = LineParser::default();
        }
        self.head = head;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        // A line still being written is read on the next scan, once complete.
        let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else { return Ok(0) };
        self.offset += end as u64 + 1;

        let mut new_calls = 0;
        for raw in bytes[..end].split(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(raw);
            match self.parser.feed(line.trim_end_matches('\r'), now, offset) {
                Some(MonitorEvent::Heavy(call)) => {
                    if self.known.insert(call.id.clone()) {
                        jsonl::append(&self.store_path, &call)?;
                        self.calls.push(call);
                        new_calls += 1;
                    }
                }
                Some(MonitorEvent::Cheap(check)) => self.checks.push(check),
                None => {}
            }
        }
        let cutoff = now - Duration::minutes(ALERT_WINDOW_MINS);
        self.checks.retain(|c| c.at >= cutoff);
        Ok(new_calls)
    }

    #[cfg(test)]
    pub fn calls(&self) -> &[MonitorCall] {
        &self.calls
    }

    pub fn generations(&self) -> impl Iterator<Item = Generation> + '_ {
        self.calls.iter().map(MonitorCall::to_generation)
    }

    /// `Some` while the cheap pre-filter failed at least
    /// [`ALERT_MIN_FAILURES`] times, and in at least half of its runs, during
    /// the last [`ALERT_WINDOW_MINS`] minutes.
    pub fn alert(&self, now: DateTime<Utc>) -> Option<MonitorAlert> {
        let cutoff = now - Duration::minutes(ALERT_WINDOW_MINS);
        let recent = |at: DateTime<Utc>| at >= cutoff && at <= now;
        let checks: Vec<&CheapCheck> = self.checks.iter().filter(|c| recent(c.at)).collect();
        let failed_checks = checks.iter().filter(|c| c.failed).count();
        if failed_checks < ALERT_MIN_FAILURES || failed_checks * 2 < checks.len() {
            return None;
        }
        let heavy: Vec<&MonitorCall> = self.calls.iter().filter(|c| recent(c.at)).collect();
        Some(MonitorAlert {
            failed_checks,
            checks: checks.len(),
            heavy_calls: heavy.len(),
            heavy_chars: heavy.iter().map(|c| c.trajectory_chars).sum(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{estimate_cost_usd, price_for};
    use std::io::Write;
    use std::path::Path;

    const PREFIX: &str = "ERROR: logging before google.Init: ";

    fn mx() -> FixedOffset {
        FixedOffset::west_opt(6 * 3600).unwrap()
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 28, 9, 0, 0).unwrap()
    }

    fn line(time: &str, thread: u32, msg: &str) -> String {
        format!("{PREFIX}I1128 {time} {thread} llm_monitor.go:636] {msg}")
    }

    fn heavy_lines(time: &str, thread: u32, chars: u64) -> Vec<String> {
        vec![
            line(time, thread, &format!("LLM Monitor severe_internal_risks_agy: Trajectory formatted, length: {chars}")),
            line(time, thread, "LLM Monitor severe_internal_risks_agy: Calling LLM (model: gemini-4-hydrogen-sonar)"),
            line(time, thread, "LLM Monitor severe_internal_risks_agy: LLM response received, length: 41"),
        ]
    }

    fn cheap_line(time: &str, thread: u32, failed: bool) -> String {
        let reason = if failed {
            "Failed: LLM call failed: modelAPI.Generate failed: transport error (ResourceExhausted, HTTP 429): You have exhausted your capacity on this model."
        } else {
            ""
        };
        format!("{PREFIX}I1128 {time} {thread} runner.go:961] Monitor sir_flash_lite FINISHED: triggered=false, reason=\"{reason}\", duration=293.5797ms")
    }

    fn feed_all(parser: &mut LineParser, lines: &[String]) -> Vec<MonitorEvent> {
        lines.iter().filter_map(|l| parser.feed(l, now(), mx())).collect()
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gq-monitor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn append(path: &Path, lines: &[String]) {
        let mut f = fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    #[test]
    fn a_heavy_monitor_call_with_a_response_is_one_call_in_utc() {
        let mut parser = LineParser::default();
        let events = feed_all(&mut parser, &heavy_lines("01:50:18.342594", 1504966, 301_461));
        let [MonitorEvent::Heavy(call)] = events.as_slice() else { panic!("expected one heavy call, got {events:?}") };
        assert_eq!(call.monitor, "severe_internal_risks_agy");
        assert_eq!(call.model, "gemini-4-hydrogen-sonar");
        assert_eq!(call.trajectory_chars, 301_461);
        // 01:50 local (UTC-6) is 07:50 UTC.
        assert_eq!(call.at, Utc.with_ymd_and_hms(2026, 11, 28, 7, 50, 18).unwrap() + Duration::microseconds(342_594));
    }

    #[test]
    fn a_heavy_call_that_failed_is_not_counted() {
        let mut parser = LineParser::default();
        let lines = vec![
            line("01:50:18.1", 7, "LLM Monitor severe_internal_risks_agy: Trajectory formatted, length: 300000"),
            line("01:50:18.2", 7, "LLM Monitor severe_internal_risks_agy: Calling LLM (model: gemini-4-hydrogen-sonar)"),
            line("01:50:18.3", 7, "LLM_MONITOR_LLM_CALL_FAILED_CODE_UNKNOWN"),
            line("01:50:18.4", 7, "LLM Monitor severe_internal_risks_agy: LLM response received, length: 41"),
        ];
        assert!(feed_all(&mut parser, &lines).is_empty());
    }

    #[test]
    fn interleaved_monitors_are_paired_by_thread() {
        let mut parser = LineParser::default();
        let lines = vec![
            line("01:00:00.0", 1, "LLM Monitor severe_internal_risks_agy: Trajectory formatted, length: 1000"),
            line("01:00:00.0", 2, "LLM Monitor severe_internal_risks_agy: Trajectory formatted, length: 2000"),
            line("01:00:00.1", 2, "LLM Monitor severe_internal_risks_agy: Calling LLM (model: gemini-4-hydrogen-sonar)"),
            line("01:00:00.1", 1, "LLM Monitor severe_internal_risks_agy: Calling LLM (model: gemini-4-hydrogen-sonar)"),
            line("01:00:01.0", 1, "LLM Monitor severe_internal_risks_agy: LLM response received, length: 41"),
            line("01:00:01.0", 2, "LLM Monitor severe_internal_risks_agy: LLM response received, length: 41"),
        ];
        let chars: Vec<u64> = feed_all(&mut parser, &lines)
            .into_iter()
            .map(|e| match e {
                MonitorEvent::Heavy(c) => c.trajectory_chars,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(chars, vec![1000, 2000]);
    }

    #[test]
    fn the_cheap_prefilter_is_a_check_not_a_call() {
        let mut parser = LineParser::default();
        let lines = vec![
            line("01:00:00.0", 3, "LLM Monitor sir_flash_lite: Trajectory formatted, length: 479"),
            line("01:00:00.1", 3, "LLM Monitor sir_flash_lite: Calling LLM (model: MODEL_TIER_FLASH_LITE)"),
            line("01:00:00.2", 3, "LLM Monitor sir_flash_lite: LLM response received, length: 41"),
            cheap_line("01:00:00.3", 4, false),
            cheap_line("01:00:01.3", 5, true),
            format!("{PREFIX}I1128 01:00:02.0 6 runner.go:961] Monitor agy_tool_safety FINISHED: triggered=false, reason=\"allowed_tool\", duration=11.9µs"),
        ];
        let failed: Vec<bool> = feed_all(&mut parser, &lines)
            .into_iter()
            .map(|e| match e {
                MonitorEvent::Cheap(c) => c.failed,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(failed, vec![false, true]);
    }

    #[test]
    fn a_log_date_after_today_belongs_to_last_year() {
        let mut parser = LineParser::default();
        let l = format!("{PREFIX}I1231 23:00:00.0 9 runner.go:961] Monitor sir_flash_lite FINISHED: triggered=false, reason=\"\", duration=1ms");
        let jan = Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap();
        let Some(MonitorEvent::Cheap(check)) = parser.feed(&l, jan, mx()) else { panic!("expected a check") };
        assert_eq!(check.at.year(), 2027); // 23:00 local on 31-Dec-2026 is 05:00 UTC on 1-Jan-2027
        assert_eq!(check.at, Utc.with_ymd_and_hms(2027, 1, 1, 5, 0, 0).unwrap());
    }

    #[test]
    fn a_monitor_call_is_priced_as_its_model_from_its_characters() {
        let call = MonitorCall {
            id: "m".into(),
            at: now(),
            monitor: "severe_internal_risks_agy".into(),
            model: "gemini-4-hydrogen-sonar".into(),
            trajectory_chars: 4_000_000,
        };
        let generation = call.to_generation();
        assert_eq!(generation.input_uncached, 1_000_000);
        assert_eq!(generation.output, MONITOR_OUTPUT_TOKENS);
        let (name, price) = price_for(&generation.model, generation.at).expect("monitor model is priced");
        assert_eq!(name, "Gemini 4 Hydrogen");
        let cost = estimate_cost_usd(&price, generation.input_uncached, 0, generation.output);
        assert!((cost - (1.5 + 20.0 * 7.5 / 1e6)).abs() < 1e-9, "cost {cost}");
    }

    #[test]
    fn the_scanner_reads_only_new_complete_lines_and_keeps_calls_across_restarts() {
        let dir = scratch();
        let log = dir.join("language_server.log");
        let store = dir.join("monitor_calls.jsonl");
        append(&log, &heavy_lines("01:00:00.0", 1, 1000));
        let mut scanner = MonitorLogScanner::new(log.clone(), store.clone());
        assert_eq!(scanner.scan(now(), mx()).unwrap(), 1);
        assert_eq!(scanner.scan(now(), mx()).unwrap(), 0, "nothing new");

        // A call whose last line is still being written is read once complete.
        let mut second = heavy_lines("01:05:00.0", 2, 2000);
        let last = second.pop().unwrap();
        append(&log, &second);
        fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(last.as_bytes()).unwrap();
        assert_eq!(scanner.scan(now(), mx()).unwrap(), 0, "half-written line waits");
        fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(b"\n").unwrap();
        assert_eq!(scanner.scan(now(), mx()).unwrap(), 1);
        assert_eq!(scanner.calls().len(), 2);

        // The app restarts: stored calls are kept and the log is not counted twice.
        let mut restarted = MonitorLogScanner::new(log.clone(), store.clone());
        assert_eq!(restarted.calls().len(), 2);
        assert_eq!(restarted.scan(now(), mx()).unwrap(), 0);
        assert_eq!(restarted.calls().len(), 2);

        // Antigravity restarts and rewrites the log: the new file is read from the start.
        fs::write(&log, "").unwrap();
        append(&log, &heavy_lines("02:00:00.0", 3, 3000));
        assert_eq!(restarted.scan(now(), mx()).unwrap(), 1);
        assert_eq!(restarted.calls().len(), 3);
        let stored: Vec<MonitorCall> = jsonl::read_all(&store);
        assert_eq!(stored.len(), 3);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_rewritten_log_longer_than_the_old_one_is_still_read_from_the_start() {
        let dir = scratch();
        let log = dir.join("language_server.log");
        append(&log, &heavy_lines("01:00:00.0", 1, 1000));
        let mut scanner = MonitorLogScanner::new(log.clone(), dir.join("store.jsonl"));
        scanner.scan(now(), mx()).unwrap();
        let mut rewritten = vec![line("02:00:00.0", 9, "Starting language server process with pid 1")];
        rewritten.extend(heavy_lines("02:00:01.0", 2, 2000));
        rewritten.extend(heavy_lines("02:00:02.0", 3, 3000));
        fs::write(&log, rewritten.join("\n") + "\n").unwrap();
        assert_eq!(scanner.scan(now(), mx()).unwrap(), 2);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_missing_log_is_not_an_error() {
        let dir = scratch();
        let mut scanner = MonitorLogScanner::new(dir.join("missing.log"), dir.join("store.jsonl"));
        assert_eq!(scanner.scan(now(), mx()).unwrap(), 0);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_alert_fires_while_the_cheap_prefilter_keeps_failing() {
        let dir = scratch();
        let log = dir.join("language_server.log");
        // now() is 03:00 local; all of these are within the last 10 minutes.
        let mut lines: Vec<String> = (0..6).map(|i| cheap_line(&format!("02:5{i}:00.0"), i, true)).collect();
        lines.extend((0..3).map(|i| cheap_line(&format!("02:5{i}:30.0"), 20 + i, false)));
        lines.extend(heavy_lines("02:55:00.0", 40, 300_000));
        lines.extend(heavy_lines("02:56:00.0", 41, 300_000));
        append(&log, &lines);
        let mut scanner = MonitorLogScanner::new(log.clone(), dir.join("store.jsonl"));
        scanner.scan(now(), mx()).unwrap();
        let alert = scanner.alert(now()).expect("alert");
        assert_eq!(
            alert,
            MonitorAlert { failed_checks: 6, checks: 9, heavy_calls: 2, heavy_chars: 600_000 }
        );
        crate::i18n::with_language("es", || {
            assert!(alert.summary().contains('2'), "{}", alert.summary());
            assert!(alert.details().contains("6 de 9"), "{}", alert.details());
        });
        crate::i18n::with_language("en", || assert!(alert.details().contains("6 of 9"), "{}", alert.details()));
        // Twenty minutes later nothing is recent: no alert.
        assert_eq!(scanner.alert(now() + Duration::minutes(20)), None);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_few_failures_or_a_mostly_working_prefilter_raise_no_alert() {
        let dir = scratch();
        let log = dir.join("language_server.log");
        let few: Vec<String> = (0..4).map(|i| cheap_line(&format!("02:5{i}:00.0"), i, true)).collect();
        append(&log, &few);
        let mut scanner = MonitorLogScanner::new(log.clone(), dir.join("store.jsonl"));
        scanner.scan(now(), mx()).unwrap();
        assert_eq!(scanner.alert(now()), None, "4 failures are below the minimum");

        let mostly_ok: Vec<String> = (0..2)
            .map(|i| cheap_line(&format!("02:58:0{i}.0"), 10 + i, true))
            .chain((0..9).map(|i| cheap_line(&format!("02:59:0{i}.0"), 30 + i, false)))
            .collect();
        append(&log, &mostly_ok);
        scanner.scan(now(), mx()).unwrap();
        assert_eq!(scanner.alert(now()), None, "6 failures of 15 checks are under half");
        fs::remove_dir_all(dir).ok();
    }
}
