//! Append-only local history of quota snapshots.
//!
//! Google's quota API only reports the current remaining fraction, so the
//! consumption of a 5 h or weekly window can only be computed afterwards from
//! a recorded series. Each line of the file is one JSON snapshot; a snapshot is
//! written only when the remaining percentage of a bucket changed, which keeps
//! the file small even with a sync every few minutes.

use crate::models::{Account, QuotaBucket};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use crate::jsonl;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Smallest change in remaining percentage that is worth a new line.
const MIN_CHANGE_PCT: f32 = 0.01;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub at: DateTime<Utc>,
    /// Lowercase account email (stable across re-linking).
    pub account: String,
    /// Bucket id as returned by Google: gemini-5h, gemini-weekly, 3p-5h, 3p-weekly.
    pub bucket: String,
    pub remaining_pct: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<DateTime<Utc>>,
}

pub struct QuotaHistory {
    path: PathBuf,
    last_pct: HashMap<(String, String), f32>,
}

impl QuotaHistory {
    pub fn default_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("GeminiQuota").join("quota_history.jsonl")
    }

    /// Opens the history at `path`, seeding the last known value of every
    /// bucket from the existing file so a restart does not duplicate lines.
    pub fn open(path: PathBuf) -> Self {
        let mut last_pct = HashMap::new();
        for snap in load_snapshots(&path) {
            last_pct.insert((snap.account, snap.bucket), snap.remaining_pct);
        }
        Self { path, last_pct }
    }

    /// Records every bucket of `acc` whose remaining percentage changed.
    /// Returns how many lines were written.
    pub fn record_account(&mut self, acc: &Account, at: DateTime<Utc>) -> io::Result<usize> {
        let account = account_key(acc);
        let buckets: [(&str, Option<&QuotaBucket>); 4] = [
            ("gemini-5h", Some(&acc.quota_5h)),
            ("gemini-weekly", Some(&acc.quota_weekly)),
            ("3p-5h", acc.quota_3p_5h.as_ref()),
            ("3p-weekly", acc.quota_3p_weekly.as_ref()),
        ];
        let mut written = 0;
        for (bucket, value) in buckets {
            let Some(value) = value else { continue };
            let snap = QuotaSnapshot {
                at,
                account: account.clone(),
                bucket: bucket.to_string(),
                remaining_pct: value.remaining_pct,
                reset_at: value.reset_at,
            };
            if self.record(snap)? {
                written += 1;
            }
        }
        Ok(written)
    }

    fn record(&mut self, snap: QuotaSnapshot) -> io::Result<bool> {
        let key = (snap.account.clone(), snap.bucket.clone());
        if let Some(&last) = self.last_pct.get(&key) {
            if (last - snap.remaining_pct).abs() < MIN_CHANGE_PCT {
                return Ok(false);
            }
        }
        jsonl::append(&self.path, &snap)?;
        self.last_pct.insert(key, snap.remaining_pct);
        Ok(true)
    }
}

fn account_key(acc: &Account) -> String {
    if acc.email.trim().is_empty() {
        acc.id.clone()
    } else {
        acc.email.trim().to_lowercase()
    }
}

/// Reads every valid snapshot in file order; malformed lines are skipped.
pub fn load_snapshots(path: &Path) -> Vec<QuotaSnapshot> {
    jsonl::read_all(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_path(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "gemini-quota-history-{}-{}.jsonl",
            name,
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        path
    }

    fn account(pct_5h: f32, pct_weekly: f32) -> Account {
        Account::new_manual(
            "Cuenta".into(),
            "User.One@Example.com".into(),
            "AI Pro".into(),
            pct_5h,
            Some(120),
            pct_weekly,
            Some(3000),
        )
    }

    #[test]
    fn writes_only_changed_buckets() {
        let path = temp_path("changed");
        let mut history = QuotaHistory::open(path.clone());
        let now = Utc::now();

        assert_eq!(history.record_account(&account(65.0, 90.0), now).unwrap(), 2);
        assert_eq!(history.record_account(&account(65.0, 90.0), now).unwrap(), 0);
        assert_eq!(history.record_account(&account(60.0, 90.0), now).unwrap(), 1);

        let snaps = load_snapshots(&path);
        assert_eq!(snaps.len(), 3);
        assert_eq!(snaps[0].account, "user.one@example.com");
        assert_eq!(snaps[0].bucket, "gemini-5h");
        assert_eq!(snaps[2].bucket, "gemini-5h");
        assert!((snaps[2].remaining_pct - 60.0).abs() < 0.001);
        assert!(snaps[0].reset_at.is_some());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn records_third_party_buckets_when_present() {
        let path = temp_path("thirdparty");
        let mut history = QuotaHistory::open(path.clone());
        let mut acc = account(50.0, 50.0);
        acc.quota_3p_5h = Some(QuotaBucket::new_5h(100.0, None));
        acc.quota_3p_weekly = Some(QuotaBucket::new_weekly(80.0, Some(60)));

        assert_eq!(history.record_account(&acc, Utc::now()).unwrap(), 4);
        let buckets: Vec<String> = load_snapshots(&path).into_iter().map(|s| s.bucket).collect();
        assert_eq!(buckets, ["gemini-5h", "gemini-weekly", "3p-5h", "3p-weekly"]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reopening_does_not_duplicate_unchanged_values() {
        let path = temp_path("reopen");
        QuotaHistory::open(path.clone())
            .record_account(&account(40.0, 70.0), Utc::now())
            .unwrap();

        let mut reopened = QuotaHistory::open(path.clone());
        assert_eq!(reopened.record_account(&account(40.0, 70.0), Utc::now()).unwrap(), 0);
        assert_eq!(reopened.record_account(&account(100.0, 70.0), Utc::now()).unwrap(), 1);
        assert_eq!(load_snapshots(&path).len(), 3);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn skips_malformed_lines() {
        let path = temp_path("malformed");
        let valid = r#"{"at":"2026-11-24T12:00:00Z","account":"a@b.c","bucket":"gemini-5h","remaining_pct":42.0}"#;
        fs::write(&path, format!("not json\n{valid}\n{{\"partial\":\n")).unwrap();

        let snaps = load_snapshots(&path);
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].reset_at, None);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_file_is_empty_history() {
        assert!(load_snapshots(&temp_path("missing")).is_empty());
    }
}
