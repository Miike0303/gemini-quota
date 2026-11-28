//! Public API prices used to estimate the API-equivalent cost of Antigravity
//! usage. Subscriptions are not billed per token, so every figure derived from
//! this table is an estimate.
//!
//! Sources (checked 2026-11-24, USD per 1M tokens, standard tier):
//! - Gemini: https://aistudio.google.com/docs/pricing (output includes thinking tokens)
//! - Claude: https://platform.claude.com/docs/en/about-claude/pricing
//! - GPT-OSS 120B: https://cloud.google.com/model-garden/partner-models/pricing

use chrono::{DateTime, NaiveDate, Utc};

pub const PRICE_SOURCES_CHECKED: &str = "2026-11-24";

/// Google plans that include Antigravity, priced per month.
/// Source: https://gemini.google/mx/subscriptions/?hl=es-419 and
/// https://gemini.google/us/subscriptions/ (checked 2026-11-24). Google does
/// not say whether the multiplier applies equally to the 5 h and weekly limits.
pub struct Plan {
    pub name: &'static str,
    /// Usage limit in units of one AI Pro quota.
    pub pro_quotas: f32,
    pub mxn_per_month: f64,
    pub usd_per_month: f64,
}

pub const AI_PRO: Plan = Plan { name: "AI Pro", pro_quotas: 1.0, mxn_per_month: 395.0, usd_per_month: 19.99 };

pub const ULTRA_PLANS: [Plan; 2] = [
    Plan { name: "AI Ultra 5x", pro_quotas: 5.0, mxn_per_month: 1_999.0, usd_per_month: 99.99 },
    Plan { name: "AI Ultra 20x", pro_quotas: 20.0, mxn_per_month: 3_949.0, usd_per_month: 199.99 },
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPrice {
    /// USD per 1M uncached input tokens.
    pub input: f64,
    /// USD per 1M output tokens.
    pub output: f64,
    /// USD per 1M cached input tokens (cache read); `None` when not published.
    pub cached_input: Option<f64>,
}

const fn price(input: f64, output: f64, cached_input: Option<f64>) -> ModelPrice {
    ModelPrice { input, output, cached_input }
}

struct PriceRule {
    /// Fragments that must all appear in the normalized model id.
    fragments: &'static [&'static str],
    name: &'static str,
    base: ModelPrice,
    /// Announced price change: (first day it applies, new price).
    change: Option<((i32, u32, u32), ModelPrice)>,
}

const RULES: &[PriceRule] = &[
    PriceRule {
        fragments: &["neon"],
        name: "Gemini 4 Neon",
        base: price(3.0, 15.0, Some(0.15)),
        change: None,
    },
    PriceRule {
        fragments: &["carbon"],
        name: "Gemini 4 Carbon",
        base: price(2.0, 10.0, Some(0.10)),
        change: Some(((2026, 12, 1), price(4.0, 20.0, Some(0.20)))),
    },
    PriceRule {
        fragments: &["argon"],
        name: "Gemini 4 Argon",
        base: price(2.0, 10.0, Some(0.10)),
        change: Some(((2026, 12, 1), price(4.0, 20.0, Some(0.20)))),
    },
    PriceRule {
        fragments: &["hydrogen"],
        name: "Gemini 4 Hydrogen",
        base: price(1.5, 7.5, Some(0.075)),
        change: None,
    },
    PriceRule {
        fragments: &["3-8", "flash"],
        name: "Gemini 3.8 Flash",
        base: price(0.75, 3.75, Some(0.075)),
        change: Some(((2027, 1, 1), price(1.5, 7.5, Some(0.15)))),
    },
    PriceRule {
        fragments: &["opus", "5-5"],
        name: "Claude Opus 5.5",
        base: price(4.0, 20.0, Some(0.20)),
        change: None,
    },
    PriceRule {
        fragments: &["sonnet", "5-5"],
        name: "Claude Sonnet 5.5",
        base: price(2.0, 10.0, Some(0.10)),
        change: None,
    },
    // Seen in local Antigravity data; leaves Antigravity on 2026-11-30.
    // Price: claude-api skill, shared/model-migration.md (USD 3 / 15) and
    // shared/prompt-caching.md (cache read 0.1x input).
    PriceRule {
        fragments: &["sonnet", "4-6"],
        name: "Claude Sonnet 4.6",
        base: price(3.0, 15.0, Some(0.30)),
        change: None,
    },
    PriceRule {
        fragments: &["gpt-oss", "120b"],
        name: "GPT-OSS 120B",
        base: price(0.09, 0.36, None),
        change: None,
    },
];

fn normalize(model_id: &str) -> String {
    model_id
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c == '.' || c == '_' || c == ' ' { '-' } else { c })
        .collect()
}

/// Display name and price in effect at `at` for a model id such as
/// `gemini-4-neon-high` or `Claude Opus 5.5`. `None` for unknown models.
pub fn price_for(model_id: &str, at: DateTime<Utc>) -> Option<(&'static str, ModelPrice)> {
    let id = normalize(model_id);
    let rule = RULES
        .iter()
        .find(|r| r.fragments.iter().all(|f| id.contains(f)))?;
    let effective = match rule.change {
        Some(((y, m, d), new_price))
            if NaiveDate::from_ymd_opt(y, m, d).is_some_and(|day| at.date_naive() >= day) =>
        {
            new_price
        }
        _ => rule.base,
    };
    Some((rule.name, effective))
}

/// Estimated USD cost. Cached tokens are charged at the cache-read price, or
/// at the input price when the model has no published cache price.
pub fn estimate_cost_usd(price: &ModelPrice, uncached_input: u64, cached_input: u64, output: u64) -> f64 {
    let per_token = |usd_per_million: f64, tokens: u64| usd_per_million * tokens as f64 / 1_000_000.0;
    per_token(price.input, uncached_input)
        + per_token(price.cached_input.unwrap_or(price.input), cached_input)
        + per_token(price.output, output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap()
    }

    #[test]
    fn matches_local_antigravity_model_ids() {
        let (name, p) = price_for("gemini-4-neon-high", day(2026, 11, 24)).unwrap();
        assert_eq!(name, "Gemini 4 Neon");
        assert_eq!(p, price(3.0, 15.0, Some(0.15)));
        assert_eq!(price_for("Gemini 3.8 Flash", day(2026, 11, 24)).unwrap().0, "Gemini 3.8 Flash");
        assert_eq!(price_for("claude-opus-5-5", day(2026, 11, 24)).unwrap().0, "Claude Opus 5.5");
        assert_eq!(price_for("Claude Sonnet 5.5", day(2026, 11, 24)).unwrap().0, "Claude Sonnet 5.5");
        assert_eq!(price_for("gpt-oss-120b", day(2026, 11, 24)).unwrap().0, "GPT-OSS 120B");
        // Ids observed in the local Antigravity databases (L8).
        assert_eq!(price_for("gemini-4-argon-trial", day(2026, 11, 24)).unwrap().0, "Gemini 4 Argon");
        assert_eq!(price_for("gemini-4-hydrogen-tiered-high", day(2026, 11, 24)).unwrap().0, "Gemini 4 Hydrogen");
        assert_eq!(price_for("gemini-3.8-flash-n", day(2026, 11, 24)).unwrap().0, "Gemini 3.8 Flash");
        assert_eq!(price_for("claude-opus-5-5-medium", day(2026, 11, 24)).unwrap().0, "Claude Opus 5.5");
        let (name, p) = price_for("claude-sonnet-4-6", day(2026, 11, 24)).unwrap();
        assert_eq!((name, p), ("Claude Sonnet 4.6", price(3.0, 15.0, Some(0.30))));
        assert_eq!(price_for("gemini-3-flash-a", day(2026, 6, 13)), None);
    }

    #[test]
    fn unknown_model_has_no_price() {
        assert_eq!(price_for("some-future-model", day(2026, 11, 24)), None);
        assert_eq!(price_for("gemini-3-5-flash", day(2026, 11, 24)), None);
    }

    #[test]
    fn applies_announced_price_changes_from_their_date() {
        assert_eq!(price_for("gemini-4-carbon", day(2026, 11, 30)).unwrap().1.input, 2.0);
        assert_eq!(price_for("gemini-4-carbon", day(2026, 12, 1)).unwrap().1.input, 4.0);
        assert_eq!(price_for("gemini-3.8-flash", day(2026, 12, 31)).unwrap().1.output, 3.75);
        assert_eq!(price_for("gemini-3.8-flash", day(2027, 1, 1)).unwrap().1.output, 7.5);
    }

    #[test]
    fn estimates_cost_per_token_class() {
        let neon = price_for("gemini-4-neon", day(2026, 11, 24)).unwrap().1;
        assert!((estimate_cost_usd(&neon, 1_000_000, 0, 1_000_000) - 18.0).abs() < 1e-9);
        assert!((estimate_cost_usd(&neon, 0, 1_000_000, 0) - 0.15).abs() < 1e-9);
        let oss = price_for("gpt-oss-120b", day(2026, 11, 24)).unwrap().1;
        assert!((estimate_cost_usd(&oss, 0, 1_000_000, 0) - 0.09).abs() < 1e-9);
    }
}
