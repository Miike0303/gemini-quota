use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMode {
    OAuth,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PoolFilter {
    GeminiOnly,
    ClaudeGptOnly,
    Both,
}

impl Default for PoolFilter {
    fn default() -> Self {
        PoolFilter::GeminiOnly
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub project_id: Option<String>,
    #[serde(default)]
    pub issued_client_id: Option<String>,
}

/// A bucket at or above this is full: Google reports exactly 100 after a reset.
pub const FULL_QUOTA_PCT: f32 = 99.99;
/// Reset times within this many seconds belong to the same quota window.
pub const SAME_WINDOW_SECS: i64 = 120;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaBucket {
    /// Percentage remaining (0.0 to 100.0)
    pub remaining_pct: f32,
    /// UTC timestamp when this quota bucket resets to 100%
    pub reset_at: Option<DateTime<Utc>>,
    /// Window length in hours (5 for 5h, 168 for weekly)
    pub window_hours: u32,
}

impl QuotaBucket {
    pub fn new_5h(pct: f32, reset_in_minutes: Option<i64>) -> Self {
        let reset_at = reset_in_minutes
            .filter(|&m| m > 0)
            .map(|m| Utc::now() + Duration::minutes(m));
        Self {
            remaining_pct: pct.clamp(0.0, 100.0),
            reset_at,
            window_hours: 5,
        }
    }

    pub fn new_weekly(pct: f32, reset_in_minutes: Option<i64>) -> Self {
        let reset_at = reset_in_minutes
            .filter(|&m| m > 0)
            .map(|m| Utc::now() + Duration::minutes(m));
        Self {
            remaining_pct: pct.clamp(0.0, 100.0),
            reset_at,
            window_hours: 168,
        }
    }

    /// Google serves the quota summary from replicas that can lag each other:
    /// one may not have seen a window that just started yet, or may report a
    /// bit less use. Within a running window the remaining quota only goes
    /// down, so a reading that would give quota back is stale and `self` is
    /// kept. A real reset (100 with no reset time), a new window or an expired
    /// one take `newer` as it comes.
    pub fn merged_with(&self, newer: QuotaBucket, now: DateTime<Utc>) -> QuotaBucket {
        let Some(running) = self.reset_at.filter(|&reset| reset > now) else {
            return newer;
        };
        match newer.reset_at {
            Some(reset)
                if (reset - running).num_seconds().abs() < SAME_WINDOW_SECS
                    && newer.remaining_pct > self.remaining_pct =>
            {
                self.clone()
            }
            None if newer.remaining_pct < FULL_QUOTA_PCT => self.clone(),
            _ => newer,
        }
    }

    pub fn check_auto_reset(&mut self) -> bool {
        if let Some(reset_time) = self.reset_at {
            if Utc::now() >= reset_time {
                self.remaining_pct = 100.0;
                self.reset_at = None;
                return true;
            }
        }
        false
    }

    pub fn seconds_until_reset(&self) -> Option<i64> {
        self.reset_at.and_then(|t| {
            let diff = (t - Utc::now()).num_seconds();
            if diff > 0 {
                Some(diff)
            } else {
                None
            }
        })
    }

    /// Clean, concise countdown string (e.g. "3h 21m", "6d 22h", or "—")
    pub fn countdown_label(&self) -> String {
        self.seconds_until_reset().map_or_else(|| "—".to_string(), crate::ui_kit::format_duration)
    }

    pub fn ensure_default_timer_if_needed(&mut self) {
        if self.remaining_pct >= 99.9 {
            self.reset_at = None;
        } else if self.reset_at.is_none() {
            self.reset_at = Some(Utc::now() + Duration::hours(self.window_hours as i64));
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub alias: String,
    pub email: String,
    pub tier: String,
    pub auth_mode: AuthMode,
    pub oauth_tokens: Option<OAuthTokens>,
    pub quota_5h: QuotaBucket,
    pub quota_weekly: QuotaBucket,
    pub quota_3p_5h: Option<QuotaBucket>,
    pub quota_3p_weekly: Option<QuotaBucket>,
    #[serde(default)]
    pub quota_argon_weekly: Option<QuotaBucket>,
    pub last_sync: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub is_syncing: bool,
    pub active_in_use: bool,
}

impl Account {
    pub fn new_manual(
        alias: String,
        email: String,
        tier: String,
        pct_5h: f32,
        reset_5h_mins: Option<i64>,
        pct_weekly: f32,
        reset_weekly_mins: Option<i64>,
    ) -> Self {
        let id = format!("acc_{}", Utc::now().timestamp_millis());
        Self {
            id,
            alias,
            email,
            tier,
            auth_mode: AuthMode::Manual,
            oauth_tokens: None,
            quota_5h: QuotaBucket::new_5h(pct_5h, reset_5h_mins),
            quota_weekly: QuotaBucket::new_weekly(pct_weekly, reset_weekly_mins),
            quota_3p_5h: None,
            quota_3p_weekly: None,
            quota_argon_weekly: None,
            last_sync: Some(Utc::now()),
            last_error: None,
            is_syncing: false,
            active_in_use: false,
        }
    }

    pub fn check_auto_resets(&mut self) -> bool {
        let mut changed = false;
        if self.quota_5h.check_auto_reset() {
            changed = true;
        }
        if self.quota_weekly.check_auto_reset() {
            changed = true;
        }
        if let Some(q) = &mut self.quota_3p_5h {
            if q.check_auto_reset() {
                changed = true;
            }
        }
        if let Some(q) = &mut self.quota_3p_weekly {
            if q.check_auto_reset() {
                changed = true;
            }
        }
        if let Some(q) = &mut self.quota_argon_weekly {
            if q.check_auto_reset() {
                changed = true;
            }
        }
        changed
    }

    /// An OAuth account whose last sync failed has no trustworthy quota data.
    pub fn quota_is_stale(&self) -> bool {
        self.auth_mode == AuthMode::OAuth && self.last_error.is_some()
    }

    /// The 5h and weekly buckets that describe `pool` for this account.
    /// "Both" uses the Gemini pool, which is the one the account is primarily used for.
    pub fn pool_buckets(&self, pool: PoolFilter) -> (QuotaBucket, QuotaBucket) {
        match pool {
            PoolFilter::ClaudeGptOnly => (
                self.quota_3p_5h
                    .clone()
                    .unwrap_or_else(|| QuotaBucket::new_5h(100.0, None)),
                self.quota_3p_weekly
                    .clone()
                    .unwrap_or_else(|| QuotaBucket::new_weekly(100.0, None)),
            ),
            PoolFilter::GeminiOnly | PoolFilter::Both => {
                (self.quota_5h.clone(), self.quota_weekly.clone())
            }
        }
    }

    pub fn recommendation_score(&self, pool: PoolFilter) -> f32 {
        if self.quota_is_stale() {
            return 0.0;
        }
        let (q5, qw) = self.pool_buckets(pool);
        if q5.remaining_pct <= 2.0 || qw.remaining_pct <= 1.0 {
            return 0.0;
        }
        let base = q5.remaining_pct * 0.65 + qw.remaining_pct * 0.35;
        let urgency_bonus = match q5.seconds_until_reset() {
            Some(secs) if secs < 7200 && q5.remaining_pct >= 15.0 => {
                18.0 * (1.0 - (secs as f32 / 7200.0))
            }
            _ => 0.0,
        };
        base + urgency_bonus
    }
}

/// The account to use now for `pool`: the highest positive score, first one on ties.
pub fn recommended_account_id(accounts: &[Account], pool: PoolFilter) -> Option<String> {
    let mut best: Option<(f32, &Account)> = None;
    for acc in accounts {
        let score = acc.recommendation_score(pool);
        if score > 0.0 && best.map_or(true, |(b, _)| score > b) {
            best = Some((score, acc));
        }
    }
    best.map(|(_, acc)| acc.id.clone())
}

/// Row order for the account list: the account marked in use is pinned
/// first, the rest follow `sort` (stable, so ties keep the manual order).
pub fn display_order(accounts: &[Account], sort: SortMode, pool: PoolFilter) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..accounts.len()).collect();
    let desc = |a: f32, b: f32| b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal);
    match sort {
        SortMode::RecommendedFirst => indices.sort_by(|&a, &b| {
            desc(accounts[a].recommendation_score(pool), accounts[b].recommendation_score(pool))
        }),
        SortMode::Highest5h => indices.sort_by(|&a, &b| {
            desc(accounts[a].pool_buckets(pool).0.remaining_pct, accounts[b].pool_buckets(pool).0.remaining_pct)
        }),
        SortMode::HighestWeekly => indices.sort_by(|&a, &b| {
            desc(accounts[a].pool_buckets(pool).1.remaining_pct, accounts[b].pool_buckets(pool).1.remaining_pct)
        }),
        SortMode::SoonestReset5h => indices
            .sort_by_key(|&i| accounts[i].pool_buckets(pool).0.seconds_until_reset().unwrap_or(i64::MAX)),
        SortMode::ManualOrder => {}
    }
    indices.sort_by_key(|&i| !accounts[i].active_in_use);
    indices
}

/// The row drawn with the raised fill: the account in use when one is
/// marked, otherwise the recommended one.
pub fn highlighted_account_id(accounts: &[Account], recommended: Option<&str>) -> Option<String> {
    accounts
        .iter()
        .find(|a| a.active_in_use)
        .map(|a| a.id.clone())
        .or_else(|| recommended.map(str::to_string))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortMode {
    RecommendedFirst,
    Highest5h,
    HighestWeekly,
    SoonestReset5h,
    ManualOrder,
}

impl SortMode {
    pub const ALL: [SortMode; 5] = [
        SortMode::RecommendedFirst,
        SortMode::Highest5h,
        SortMode::HighestWeekly,
        SortMode::SoonestReset5h,
        SortMode::ManualOrder,
    ];

    pub fn label(&self) -> String {
        crate::i18n::t(match self {
            SortMode::RecommendedFirst => "sort.recommended",
            SortMode::Highest5h => "sort.highest_5h",
            SortMode::HighestWeekly => "sort.highest_weekly",
            SortMode::SoonestReset5h => "sort.soonest_reset",
            SortMode::ManualOrder => "sort.manual",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub accounts: Vec<Account>,
    pub auto_sync_minutes: u32,
    pub always_on_top: bool,
    pub pinned_open: bool,
    pub compact_mode: bool,
    pub sort_mode: SortMode,
    #[serde(default)]
    pub pool_filter: PoolFilter,
    pub oauth_client_id: String,
    pub oauth_client_secret: String,
    pub show_3p_quotas: bool,
    /// UI language code; `None` follows the Windows UI language.
    #[serde(default)]
    pub language: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            accounts: Vec::new(),
            auto_sync_minutes: 3,
            always_on_top: true,
            pinned_open: true,
            compact_mode: false,
            sort_mode: SortMode::RecommendedFirst,
            pool_filter: PoolFilter::GeminiOnly,
            oauth_client_id: String::new(),
            oauth_client_secret: String::new(),
            show_3p_quotas: true,
            language: None,
        }
    }
}

fn legacy_client_id_is(id: &str) -> bool {
    !id.is_empty() && crate::oauth_client::legacy_client().is_some_and(|(legacy, _)| legacy == id)
}

impl AppConfig {
    /// A usable client has both an id and a secret.
    pub fn has_client(&self) -> bool {
        !self.oauth_client_id.trim().is_empty() && !self.oauth_client_secret.trim().is_empty()
    }

    pub fn clear_client(&mut self) {
        self.oauth_client_id.clear();
        self.oauth_client_secret.clear();
    }

    /// Takes a detected client unless a full one is already set. Returns whether it was taken.
    pub fn adopt_client(&mut self, id: String, secret: String) -> bool {
        if self.has_client() {
            return false;
        }
        (self.oauth_client_id, self.oauth_client_secret) = (id, secret);
        true
    }

    pub fn config_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        let dir = base.join("GeminiQuota");
        let _ = fs::create_dir_all(&dir);
        dir.join("accounts_config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
                // A config that still holds the Gemini CLI client is cleared, so the
                // Antigravity client is resolved again and new logins fetch its quota pools.
                if legacy_client_id_is(&cfg.oauth_client_id) {
                    cfg.oauth_client_id.clear();
                    cfg.oauth_client_secret.clear();
                }
                for acc in &mut cfg.accounts {
                    acc.is_syncing = false;
                    acc.check_auto_resets();
                }
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_client_needs_both_id_and_secret() {
        let mut cfg = AppConfig::default();
        assert!(!cfg.has_client());
        cfg.oauth_client_id = "id".into();
        assert!(!cfg.has_client());
        cfg.oauth_client_secret = "  ".into();
        assert!(!cfg.has_client());
        cfg.oauth_client_secret = "secret".into();
        assert!(cfg.has_client());
    }

    #[test]
    fn detected_client_fills_a_partial_config_but_never_replaces_a_full_one() {
        let mut partial = AppConfig::default();
        partial.oauth_client_id = "typed-id".into();
        assert!(partial.adopt_client("det-id".into(), "det-secret".into()));
        assert_eq!((partial.oauth_client_id.as_str(), partial.oauth_client_secret.as_str()), ("det-id", "det-secret"));

        let mut full = AppConfig::default();
        full.oauth_client_id = "mine".into();
        full.oauth_client_secret = "mine-secret".into();
        assert!(!full.adopt_client("det-id".into(), "det-secret".into()));
        assert_eq!(full.oauth_client_id, "mine");
    }

    #[test]
    fn clearing_the_client_empties_both_fields() {
        let mut cfg = AppConfig::default();
        cfg.oauth_client_id = "id".into();
        cfg.oauth_client_secret = "secret".into();
        cfg.clear_client();
        assert!(cfg.oauth_client_id.is_empty() && cfg.oauth_client_secret.is_empty());
    }

    use super::*;

    fn oauth_account(err: Option<&str>) -> Account {
        let mut acc = Account::new_manual(
            "A".into(),
            "a@example.com".into(),
            "AI Pro".into(),
            100.0,
            None,
            100.0,
            None,
        );
        acc.auth_mode = AuthMode::OAuth;
        acc.last_error = err.map(String::from);
        acc
    }

    #[test]
    fn oauth_account_with_sync_error_has_stale_quota_and_is_not_recommended() {
        let acc = oauth_account(Some("HTTP 403"));
        assert!(acc.quota_is_stale());
        assert_eq!(acc.recommendation_score(PoolFilter::GeminiOnly), 0.0);
    }

    #[test]
    fn healthy_oauth_account_keeps_its_recommendation() {
        let acc = oauth_account(None);
        assert!(!acc.quota_is_stale());
        assert!(acc.recommendation_score(PoolFilter::GeminiOnly) > 0.0);
    }

    #[test]
    fn manual_account_is_never_stale() {
        let mut acc = oauth_account(Some("old error"));
        acc.auth_mode = AuthMode::Manual;
        assert!(!acc.quota_is_stale());
        assert!(acc.recommendation_score(PoolFilter::GeminiOnly) > 0.0);
    }

    fn with_id(mut acc: Account, id: &str) -> Account {
        acc.id = id.to_string();
        acc
    }

    #[test]
    fn recommendation_follows_the_selected_pool() {
        let mut a = with_id(oauth_account(None), "a");
        a.quota_3p_5h = Some(QuotaBucket::new_5h(10.0, Some(200)));
        let mut b = with_id(oauth_account(None), "b");
        b.quota_5h = QuotaBucket::new_5h(20.0, Some(200));
        b.quota_3p_5h = Some(QuotaBucket::new_5h(90.0, Some(200)));
        let accounts = vec![a, b];
        assert_eq!(recommended_account_id(&accounts, PoolFilter::GeminiOnly).as_deref(), Some("a"));
        assert_eq!(recommended_account_id(&accounts, PoolFilter::ClaudeGptOnly).as_deref(), Some("b"));
    }

    #[test]
    fn recommendation_tie_goes_to_the_first_account() {
        let accounts = vec![with_id(oauth_account(None), "first"), with_id(oauth_account(None), "second")];
        assert_eq!(recommended_account_id(&accounts, PoolFilter::GeminiOnly).as_deref(), Some("first"));
    }

    #[test]
    fn no_recommendation_when_every_account_is_stale() {
        let accounts = vec![oauth_account(Some("HTTP 403"))];
        assert_eq!(recommended_account_id(&accounts, PoolFilter::GeminiOnly), None);
    }

    /// Three accounts with 5 h quota 30 / 90 / 60 %.
    fn three_accounts() -> Vec<Account> {
        [("low", 30.0), ("high", 90.0), ("mid", 60.0)]
            .into_iter()
            .map(|(id, pct)| {
                let mut acc = with_id(oauth_account(None), id);
                acc.quota_5h = QuotaBucket::new_5h(pct, Some(200));
                acc
            })
            .collect()
    }

    fn ids(accounts: &[Account], order: Vec<usize>) -> Vec<&str> {
        order.into_iter().map(|i| accounts[i].id.as_str()).collect()
    }

    #[test]
    fn without_an_account_in_use_the_sort_mode_decides_the_order() {
        let accounts = three_accounts();
        let order = |sort| ids(&accounts, display_order(&accounts, sort, PoolFilter::GeminiOnly));
        assert_eq!(order(SortMode::Highest5h), ["high", "mid", "low"]);
        assert_eq!(order(SortMode::RecommendedFirst), ["high", "mid", "low"]);
        assert_eq!(order(SortMode::ManualOrder), ["low", "high", "mid"]);
        assert_eq!(highlighted_account_id(&accounts, Some("high")).as_deref(), Some("high"));
    }

    #[test]
    fn the_account_in_use_is_pinned_first_and_highlighted() {
        let mut accounts = three_accounts();
        accounts[0].active_in_use = true; // "low", not the recommended one
        let recommended = recommended_account_id(&accounts, PoolFilter::GeminiOnly);
        assert_eq!(recommended.as_deref(), Some("high"));
        for sort in SortMode::ALL {
            let order = ids(&accounts, display_order(&accounts, sort, PoolFilter::GeminiOnly));
            assert_eq!(order[0], "low", "{sort:?}");
        }
        assert_eq!(
            ids(&accounts, display_order(&accounts, SortMode::Highest5h, PoolFilter::GeminiOnly)),
            ["low", "high", "mid"]
        );
        assert_eq!(highlighted_account_id(&accounts, recommended.as_deref()).as_deref(), Some("low"));
    }

    #[test]
    fn a_config_saved_before_languages_existed_still_loads() {
        let mut json = serde_json::to_value(AppConfig::default()).unwrap();
        json.as_object_mut().unwrap().remove("language");
        let cfg: AppConfig = serde_json::from_value(json).expect("old config without `language`");
        assert_eq!(cfg.language, None);

        let saved = AppConfig { language: Some("es".into()), ..AppConfig::default() };
        let back: AppConfig = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(back.language.as_deref(), Some("es"));
    }
}
