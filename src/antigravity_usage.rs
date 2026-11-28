//! Per-generation token usage read from Google Antigravity's local storage.
//!
//! Antigravity keeps one SQLite database per conversation under
//! `~/.gemini/antigravity/conversations/`. Table `gen_metadata` stores one
//! undocumented protobuf blob per model generation. Field map, verified on
//! 11,341 rows of 360 databases (2026-11-24):
//!
//! | path    | meaning                                              |
//! |---------|------------------------------------------------------|
//! | `1.19`  | model id, e.g. `gemini-4-neon`                       |
//! | `1.4.2` | input tokens, excluding cached tokens                |
//! | `1.4.3` | output tokens (thinking + visible response)          |
//! | `1.4.5` | cached input tokens (cache read)                     |
//! | `1.4.7` | unique message id (`bot-<uuid>`)                     |
//! | `1.4.9` | thinking tokens                                      |
//! | `2`     | indices of the steps the generation produced         |
//!
//! The time comes from `steps.metadata` field 1 (`{1: seconds, 2: nanos}`).
//! The Google account is not stored anywhere, so [`AccountTimeline`] records
//! which account Antigravity is logged into while this app runs.

use crate::jsonl;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, PartialEq)]
pub struct Generation {
    pub id: String,
    pub at: DateTime<Utc>,
    pub model: String,
    pub input_uncached: u64,
    pub cached_input: u64,
    /// Includes thinking tokens.
    pub output: u64,
    pub thinking: u64,
}

/// Minimal protobuf wire-format reader: only what the field map above needs.
mod pb {
    pub enum Value<'a> {
        Varint(u64),
        Bytes(&'a [u8]),
    }

    pub fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
        let mut result = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = *buf.get(*pos)?;
            *pos += 1;
            if shift >= 64 {
                return None;
            }
            result |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(result);
            }
            shift += 7;
        }
    }

    /// Top-level fields of `buf`, in order; stops at the first malformed field.
    pub fn fields(buf: &[u8]) -> Vec<(u64, Value<'_>)> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < buf.len() {
            let Some(key) = read_varint(buf, &mut pos) else { break };
            match key & 7 {
                0 => match read_varint(buf, &mut pos) {
                    Some(v) => out.push((key >> 3, Value::Varint(v))),
                    None => break,
                },
                1 => pos += 8,
                2 => {
                    let Some(len) = read_varint(buf, &mut pos) else { break };
                    let Some(end) = usize::try_from(len).ok().and_then(|l| pos.checked_add(l)) else {
                        break;
                    };
                    if end > buf.len() {
                        break;
                    }
                    out.push((key >> 3, Value::Bytes(&buf[pos..end])));
                    pos = end;
                }
                5 => pos += 4,
                _ => break,
            }
        }
        out
    }

    pub fn bytes(buf: &[u8], field: u64) -> Option<&[u8]> {
        fields(buf).into_iter().find_map(|(f, v)| match v {
            Value::Bytes(b) if f == field => Some(b),
            _ => None,
        })
    }

    pub fn varint(buf: &[u8], field: u64) -> Option<u64> {
        fields(buf).into_iter().find_map(|(f, v)| match v {
            Value::Varint(n) if f == field => Some(n),
            _ => None,
        })
    }

    /// Repeated varint field, packed or not.
    pub fn repeated_varints(buf: &[u8], field: u64) -> Vec<u64> {
        let mut out = Vec::new();
        for (f, v) in fields(buf) {
            if f != field {
                continue;
            }
            match v {
                Value::Varint(n) => out.push(n),
                Value::Bytes(b) => {
                    let mut pos = 0;
                    while pos < b.len() {
                        match read_varint(b, &mut pos) {
                            Some(n) => out.push(n),
                            None => break,
                        }
                    }
                }
            }
        }
        out
    }
}

struct ParsedGeneration {
    /// Message id (`1.4.7`), else provider response id (`1.4.11`, the only
    /// one present in the June 2026 format), else `None`.
    id: Option<String>,
    model: String,
    input_uncached: u64,
    cached_input: u64,
    output: u64,
    thinking: u64,
    steps: Vec<u64>,
}

/// `None` for rows without usage (errors, cancelled or in-progress calls).
/// Protobuf omits zero values, so a missing count means 0; a usage block with
/// no tokens at all is not a call.
fn parse_generation(data: &[u8]) -> Option<ParsedGeneration> {
    let body = pb::bytes(data, 1)?;
    let usage = pb::bytes(body, 4)?;
    let input_uncached = pb::varint(usage, 2).unwrap_or(0);
    let cached_input = pb::varint(usage, 5).unwrap_or(0);
    let output = pb::varint(usage, 3).unwrap_or(0);
    if input_uncached == 0 && cached_input == 0 && output == 0 {
        return None;
    }
    let text = |field| {
        pb::bytes(usage, field)
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let id = text(7).or_else(|| text(11));
    let model = pb::bytes(body, 19)
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or_default()
        .to_string();
    Some(ParsedGeneration {
        id,
        model,
        input_uncached,
        cached_input,
        output,
        thinking: pb::varint(usage, 9).unwrap_or(0),
        steps: pb::repeated_varints(data, 2),
    })
}

fn step_time(metadata: &[u8]) -> Option<DateTime<Utc>> {
    let ts = pb::bytes(metadata, 1)?;
    let secs = i64::try_from(pb::varint(ts, 1)?).ok()?;
    let nanos = u32::try_from(pb::varint(ts, 2).unwrap_or(0)).ok()?;
    DateTime::from_timestamp(secs, nanos)
}

/// Reads every generation with usage from one conversation database. The
/// database is opened read-only (never `immutable`: the newest rows live in
/// the WAL file while Antigravity is running).
pub fn read_conversation_db(path: &Path) -> rusqlite::Result<Vec<Generation>> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(2))?;

    let db_name = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    let mut parsed = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT idx, data FROM gen_metadata")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<Vec<u8>>>(1)?))
        })?;
        for row in rows {
            let (idx, data) = row?;
            if let Some(mut gen) = data.as_deref().and_then(parse_generation) {
                gen.id.get_or_insert_with(|| format!("{db_name}#{idx}"));
                parsed.push(gen);
            }
        }
    }
    if parsed.is_empty() {
        return Ok(Vec::new());
    }

    let mut times: HashMap<u64, DateTime<Utc>> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT idx, metadata FROM steps")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<Vec<u8>>>(1)?))
        })?;
        for row in rows {
            let (idx, metadata) = row?;
            if let (Ok(idx), Some(at)) = (u64::try_from(idx), metadata.as_deref().and_then(step_time)) {
                times.insert(idx, at);
            }
        }
    }

    Ok(parsed
        .into_iter()
        .filter_map(|p| {
            let at = p.steps.iter().filter_map(|i| times.get(i)).min().copied()?;
            Some(Generation {
                id: p.id?,
                at,
                model: p.model,
                input_uncached: p.input_uncached,
                cached_input: p.cached_input,
                output: p.output,
                thinking: p.thinking,
            })
        })
        .collect())
}

type FileStamp = (Option<SystemTime>, Option<SystemTime>);

/// Scans conversation folders, re-reading only databases whose file or WAL
/// changed since the previous scan.
pub struct UsageScanner {
    dirs: Vec<PathBuf>,
    cache: HashMap<PathBuf, (FileStamp, Vec<Generation>)>,
}

#[derive(Debug, Default)]
pub struct ScanResult {
    /// Deduplicated by id, oldest first.
    pub generations: Vec<Generation>,
    pub unreadable_dbs: usize,
}

impl UsageScanner {
    pub fn new(dirs: Vec<PathBuf>) -> Self {
        Self { dirs, cache: HashMap::new() }
    }

    /// Antigravity IDE and Antigravity CLI conversation folders.
    pub fn default_dirs() -> Vec<PathBuf> {
        let Some(home) = dirs::home_dir() else { return Vec::new() };
        vec![
            home.join(".gemini").join("antigravity").join("conversations"),
            home.join(".gemini").join("antigravity-cli").join("conversations"),
        ]
    }

    pub fn scan(&mut self) -> ScanResult {
        let mut unreadable_dbs = 0;
        for dir in &self.dirs {
            let Ok(entries) = fs::read_dir(dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("db") {
                    continue;
                }
                let stamp = file_stamp(&path);
                if self.cache.get(&path).is_some_and(|(s, _)| *s == stamp) {
                    continue;
                }
                match read_conversation_db(&path) {
                    Ok(gens) => {
                        self.cache.insert(path, (stamp, gens));
                    }
                    // Keep the last good read of a database that is briefly locked.
                    Err(_) => unreadable_dbs += 1,
                }
            }
        }

        let mut by_id: HashMap<&str, &Generation> = HashMap::new();
        for (_, gens) in self.cache.values() {
            for gen in gens {
                by_id.insert(gen.id.as_str(), gen);
            }
        }
        let mut generations: Vec<Generation> = by_id.into_values().cloned().collect();
        generations.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)));
        ScanResult { generations, unreadable_dbs }
    }
}

fn file_stamp(db: &Path) -> FileStamp {
    let modified = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    (modified(db), modified(Path::new(&wal)))
}

/// Account Antigravity is currently logged into, from its `app_storage.json`.
pub fn read_antigravity_login(app_storage: &Path) -> Option<String> {
    let raw = fs::read_to_string(app_storage).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let email = value.get("agy.onboarding.lastLoginUsername")?.as_str()?.trim();
    (!email.is_empty()).then(|| email.to_lowercase())
}

pub fn antigravity_app_storage_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Antigravity")
        .join("app_storage.json")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountChange {
    pub at: DateTime<Utc>,
    pub account: String,
}

/// While the app runs, the current account is re-recorded at least this often,
/// so a stretch without entries means the app was not running.
pub const HEARTBEAT_SECS: i64 = 300;
/// An entry vouches for the account up to this long after it: one heartbeat
/// plus the worker's 30 s poll and some slack.
pub const COVERAGE_SECS: i64 = HEARTBEAT_SECS + 60;

/// Append-only record of which account Antigravity was logged into, so each
/// generation can be attributed to the account active at its time. Periods
/// with no recent entry (the app was closed or the PC asleep) stay
/// unattributed instead of being assigned to the last known account.
pub struct AccountTimeline {
    path: PathBuf,
    entries: Vec<AccountChange>,
}

impl AccountTimeline {
    pub fn default_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("GeminiQuota")
            .join("antigravity_accounts.jsonl")
    }

    pub fn open(path: PathBuf) -> Self {
        let mut entries: Vec<AccountChange> = jsonl::read_all(&path);
        entries.sort_by_key(|e| e.at);
        Self { path, entries }
    }

    /// Appends `account` when it differs from the last recorded one, or as a
    /// heartbeat when the last entry is `HEARTBEAT_SECS` old or more.
    pub fn observe(&mut self, account: &str, at: DateTime<Utc>) -> io::Result<bool> {
        if let Some(last) = self.entries.last() {
            if last.account == account && (at - last.at).num_seconds() < HEARTBEAT_SECS {
                return Ok(false);
            }
        }
        let change = AccountChange { at, account: account.to_string() };
        jsonl::append(&self.path, &change)?;
        self.entries.push(change);
        Ok(true)
    }

    /// Latest entry at or before `at`, if it still vouches for `at`.
    fn covering_entry(&self, at: DateTime<Utc>) -> Option<&AccountChange> {
        let idx = self.entries.partition_point(|e| e.at <= at);
        let entry = self.entries.get(idx.checked_sub(1)?)?;
        ((at - entry.at).num_seconds() <= COVERAGE_SECS).then_some(entry)
    }

    /// Account logged in at `at`; `None` when the app was not recording then.
    pub fn account_at(&self, at: DateTime<Utc>) -> Option<&str> {
        self.covering_entry(at).map(|e| e.account.as_str())
    }

    /// True when every instant of `from..=to` was being recorded.
    pub fn covers(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> bool {
        if to < from {
            return true;
        }
        let Some(first) = self.covering_entry(from) else {
            return false;
        };
        let mut last_at = first.at;
        for entry in self.entries.iter().skip_while(|e| e.at <= from).take_while(|e| e.at <= to) {
            if (entry.at - last_at).num_seconds() > COVERAGE_SECS {
                return false;
            }
            last_at = entry.at;
        }
        (to - last_at).num_seconds() <= COVERAGE_SECS
    }

    pub fn first_observation(&self) -> Option<DateTime<Utc>> {
        self.entries.first().map(|e| e.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn enc_varint(mut n: u64, out: &mut Vec<u8>) {
        loop {
            let byte = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    fn varint_field(field: u64, n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        enc_varint(field << 3, &mut out);
        enc_varint(n, &mut out);
        out
    }

    fn bytes_field(field: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        enc_varint((field << 3) | 2, &mut out);
        enc_varint(payload.len() as u64, &mut out);
        out.extend_from_slice(payload);
        out
    }

    fn packed(field: u64, values: &[u64]) -> Vec<u8> {
        let mut payload = Vec::new();
        for &v in values {
            enc_varint(v, &mut payload);
        }
        bytes_field(field, &payload)
    }

    fn gen_blob(id: &str, model: &str, usage: [u64; 4], steps: &[u64]) -> Vec<u8> {
        let [input, output, cached, thinking] = usage;
        let usage = [
            varint_field(2, input),
            varint_field(3, output),
            varint_field(5, cached),
            varint_field(6, 24),
            bytes_field(7, id.as_bytes()),
            varint_field(9, thinking),
        ]
        .concat();
        let body = [varint_field(3, 1532), bytes_field(4, &usage), bytes_field(19, model.as_bytes())].concat();
        [bytes_field(1, &body), packed(2, steps)].concat()
    }

    fn step_meta(secs: u64, nanos: u64) -> Vec<u8> {
        bytes_field(1, &[varint_field(1, secs), varint_field(2, nanos)].concat())
    }

    fn temp_path(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("gemini-quota-agy-{}-{}", name, std::process::id()));
        let _ = fs::remove_file(&path);
        path
    }

    fn make_db(path: &Path, gens: &[Vec<u8>], steps: &[(i64, Vec<u8>)]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB, size INTEGER);
             CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB);",
        )
        .unwrap();
        for (i, data) in gens.iter().enumerate() {
            conn.execute("INSERT INTO gen_metadata (idx, data, size) VALUES (?1, ?2, ?3)", (i as i64, data, data.len() as i64))
                .unwrap();
        }
        for (idx, meta) in steps {
            conn.execute("INSERT INTO steps (idx, step_type, metadata) VALUES (?1, 1, ?2)", (idx, meta)).unwrap();
        }
    }

    #[test]
    fn reads_usage_model_and_earliest_step_time() {
        let path = temp_path("read.db");
        make_db(
            &path,
            &[
                gen_blob("bot-1", "gemini-4-neon", [3686, 194, 223590, 97], &[4, 5]),
                // Error row: no usage block, must be skipped.
                [bytes_field(1, &varint_field(3, 1532)), bytes_field(5, b"quota")].concat(),
                gen_blob("bot-2", "claude-opus-5-5-medium", [10, 20, 0, 0], &[6]),
            ],
            &[(4, step_meta(1_764_000_100, 0)), (5, step_meta(1_764_000_050, 500)), (6, step_meta(1_764_000_200, 0))],
        );

        let gens = read_conversation_db(&path).unwrap();
        assert_eq!(gens.len(), 2);
        assert_eq!(
            gens[0],
            Generation {
                id: "bot-1".into(),
                at: Utc.timestamp_opt(1_764_000_050, 500).unwrap(),
                model: "gemini-4-neon".into(),
                input_uncached: 3686,
                cached_input: 223590,
                output: 194,
                thinking: 97,
            }
        );
        assert_eq!(gens[1].model, "claude-opus-5-5-medium");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn june_format_without_message_id_uses_response_id_then_row() {
        let usage_without_id = |extra: Vec<u8>| {
            let usage = [varint_field(2, 9978), varint_field(3, 479), varint_field(9, 355), extra].concat();
            let body = [bytes_field(4, &usage), bytes_field(19, b"gemini-3-flash-a")].concat();
            [packed(2, &[1]), bytes_field(1, &body)].concat()
        };
        let path = temp_path("june.db");
        make_db(
            &path,
            &[usage_without_id(bytes_field(11, b"resp-abc")), usage_without_id(Vec::new())],
            &[(1, step_meta(1_781_307_455, 954_800_500))],
        );

        let ids: Vec<String> = read_conversation_db(&path).unwrap().into_iter().map(|g| g.id).collect();
        let stem = path.file_stem().unwrap().to_str().unwrap();
        assert_eq!(ids, ["resp-abc".to_string(), format!("{stem}#1")]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn skips_generations_without_step_time() {
        let path = temp_path("notime.db");
        make_db(&path, &[gen_blob("bot-1", "gemini-4-neon", [1, 1, 0, 0], &[9])], &[(1, step_meta(1_764_000_000, 0))]);
        assert!(read_conversation_db(&path).unwrap().is_empty());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn accepts_unpacked_step_indices() {
        let blob = [gen_blob("bot-1", "m", [1, 2, 3, 0], &[]), varint_field(2, 7), varint_field(2, 8)].concat();
        let parsed = parse_generation(&blob).unwrap();
        assert_eq!(parsed.steps, [7, 8]);
    }

    #[test]
    fn truncated_blob_is_not_a_generation() {
        let blob = gen_blob("bot-1", "m", [1, 2, 3, 0], &[1]);
        assert!(parse_generation(&blob[..blob.len() / 2]).is_none());
    }

    #[test]
    fn scanner_deduplicates_by_id_across_databases() {
        let dir = temp_path("scan-dir");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let steps = [(1, step_meta(1_764_000_000, 0))];
        make_db(&dir.join("a.db"), &[gen_blob("bot-1", "m", [1, 1, 0, 0], &[1])], &steps);
        make_db(&dir.join("b.db"), &[gen_blob("bot-1", "m", [1, 1, 0, 0], &[1]), gen_blob("bot-2", "m", [2, 2, 0, 0], &[1])], &steps);
        fs::write(dir.join("notes.txt"), "ignored").unwrap();

        let mut scanner = UsageScanner::new(vec![dir.clone(), dir.join("missing")]);
        let first = scanner.scan();
        let ids: Vec<&str> = first.generations.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, ["bot-1", "bot-2"]);
        assert_eq!(first.unreadable_dbs, 0);
        assert_eq!(scanner.scan().generations.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_login_from_app_storage() {
        let path = temp_path("app_storage.json");
        fs::write(&path, r#"{"agy.onboarding.lastLoginUsername":" User.One@Example.com ","other":1}"#).unwrap();
        assert_eq!(read_antigravity_login(&path).as_deref(), Some("user.one@example.com"));
        fs::write(&path, r#"{"agy.onboarding.lastLoginUsername":""}"#).unwrap();
        assert_eq!(read_antigravity_login(&path), None);
        fs::write(&path, "not json").unwrap();
        assert_eq!(read_antigravity_login(&path), None);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn timeline_attributes_by_time_and_persists() {
        let path = temp_path("timeline.jsonl");
        let t = |m: u32| Utc.with_ymd_and_hms(2026, 11, 24, 12, m, 0).unwrap();
        let mut timeline = AccountTimeline::open(path.clone());
        assert!(timeline.observe("a@x.com", t(0)).unwrap());
        assert!(!timeline.observe("a@x.com", t(4)).unwrap());
        assert!(timeline.observe("a@x.com", t(5)).unwrap(), "heartbeat after 5 min");
        assert!(timeline.observe("b@x.com", t(7)).unwrap());

        let reopened = AccountTimeline::open(path.clone());
        assert_eq!(reopened.account_at(t(0) - chrono::Duration::seconds(1)), None);
        assert_eq!(reopened.account_at(t(6)), Some("a@x.com"));
        assert_eq!(reopened.account_at(t(7)), Some("b@x.com"));
        assert_eq!(reopened.account_at(t(13)), Some("b@x.com"));
        assert_eq!(reopened.first_observation(), Some(t(0)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn calls_while_the_app_was_closed_stay_unattributed() {
        let path = temp_path("gap.jsonl");
        let at = |h: u32, m: u32| Utc.with_ymd_and_hms(2026, 11, 24, h, m, 0).unwrap();
        let mut timeline = AccountTimeline::open(path.clone());
        for m in (0..=60).step_by(5) {
            timeline.observe("a@x.com", at(9, 0) + chrono::Duration::minutes(m)).unwrap();
        }
        // App closed from 10:00 to 14:00.
        timeline.observe("b@x.com", at(14, 0)).unwrap();

        assert_eq!(timeline.account_at(at(9, 30)), Some("a@x.com"));
        assert_eq!(timeline.account_at(at(12, 0)), None);
        assert_eq!(timeline.account_at(at(14, 3)), Some("b@x.com"));
        assert!(timeline.covers(at(9, 0), at(10, 0)));
        assert!(!timeline.covers(at(9, 30), at(14, 0)));
        assert!(!timeline.covers(at(8, 0), at(9, 30)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn zero_output_call_still_counts_its_input() {
        let usage = [varint_field(2, 16_042), bytes_field(7, b"bot-x")].concat();
        let blob = [bytes_field(1, &bytes_field(4, &usage)), packed(2, &[1])].concat();
        let parsed = parse_generation(&blob).unwrap();
        assert_eq!((parsed.input_uncached, parsed.output), (16_042, 0));

        let empty = [bytes_field(1, &bytes_field(4, &bytes_field(7, b"bot-y"))), packed(2, &[1])].concat();
        assert!(parse_generation(&empty).is_none());
    }

    /// Reads the real Antigravity folders; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn real_antigravity_scan() {
        let result = UsageScanner::new(UsageScanner::default_dirs()).scan();
        let mut per_model: HashMap<&str, usize> = HashMap::new();
        for g in &result.generations {
            *per_model.entry(g.model.as_str()).or_default() += 1;
        }
        println!("generations: {} unreadable dbs: {}", result.generations.len(), result.unreadable_dbs);
        println!("per model: {per_model:?}");
        if let (Some(first), Some(last)) = (result.generations.first(), result.generations.last()) {
            println!("range: {} .. {}", first.at, last.at);
        }
        assert!(!result.generations.is_empty());
    }
}
