//! Resolves the OAuth clients at runtime, so no client id or secret lives in
//! the source tree.
//!
//! The Antigravity client comes from, in order: the saved config, the
//! `GEMINI_QUOTA_OAUTH_CLIENT_ID` / `GEMINI_QUOTA_OAUTH_CLIENT_SECRET`
//! environment variables, and detection. Detection scans the Antigravity
//! language server for client ids and secrets and keeps the one pair that
//! refreshes the IDE's own stored token. The legacy Gemini CLI client is read
//! from the local `@google/gemini-cli` bundle.

use crate::i18n::{t, tf};
use std::io::Read;
use std::path::PathBuf;
use std::sync::OnceLock;

pub const ENV_CLIENT_ID: &str = "GEMINI_QUOTA_OAUTH_CLIENT_ID";
pub const ENV_CLIENT_SECRET: &str = "GEMINI_QUOTA_OAUTH_CLIENT_SECRET";
pub fn not_found_msg() -> String {
    t("oauth.not_found")
}
pub fn detecting_msg() -> String {
    t("oauth.detecting")
}
pub fn legacy_unavailable_msg() -> String {
    t("oauth.legacy_unavailable")
}

/// Most id/secret pairs tried against Google while detecting.
const MAX_PAIRS: usize = 25;
const ID_SUFFIX: &[u8] = b".apps.googleusercontent.com";
const SECRET_PREFIX: &[u8] = b"GOCSPX-";
const SECRET_BODY_LEN: usize = 28;
const ID_BODY_LEN: usize = 32;
const CHUNK: usize = 4 << 20;
/// Longer than any match, so a match cut by a chunk edge shows up whole in the next chunk.
const OVERLAP: usize = 96;

pub type Client = (String, String);

#[derive(Debug, Default, PartialEq)]
pub struct Candidates {
    pub ids: Vec<String>,
    pub secrets: Vec<String>,
}

impl Candidates {
    fn add_id(&mut self, id: String) {
        if !self.ids.contains(&id) {
            self.ids.push(id);
        }
    }

    fn add_secret(&mut self, secret: String) {
        if !self.secrets.contains(&secret) {
            self.secrets.push(secret);
        }
    }

    fn merge(&mut self, other: Candidates) {
        other.ids.into_iter().for_each(|i| self.add_id(i));
        other.secrets.into_iter().for_each(|s| self.add_secret(s));
    }
}

fn find_all(hay: &[u8], needle: &[u8]) -> Vec<usize> {
    let mut hits = Vec::new();
    let mut from = 0;
    while let Some(p) = hay[from..].iter().position(|&b| b == needle[0]) {
        let at = from + p;
        if hay.len() - at < needle.len() {
            break;
        }
        if &hay[at..at + needle.len()] == needle {
            hits.push(at);
        }
        from = at + 1;
    }
    hits
}

fn scan_slice(window: &[u8], first: bool, out: &mut Candidates) {
    for end in find_all(window, ID_SUFFIX) {
        let Some(body_start) = end.checked_sub(ID_BODY_LEN) else { continue };
        let body = &window[body_start..end];
        if !body.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
            continue;
        }
        let Some(dash) = body_start.checked_sub(1).filter(|&d| window[d] == b'-') else { continue };
        let mut start = dash;
        while start > 0 && window[start - 1].is_ascii_digit() && dash - start < 20 {
            start -= 1;
        }
        // A digit run cut by the window start may be a fragment of a longer one.
        if dash - start < 6 || (start == 0 && !first) {
            continue;
        }
        let end_all = end + ID_SUFFIX.len();
        if let Ok(id) = std::str::from_utf8(&window[start..end_all]) {
            out.add_id(id.to_string());
        }
    }
    for at in find_all(window, SECRET_PREFIX) {
        let from = at + SECRET_PREFIX.len();
        let Some(body) = window.get(from..from + SECRET_BODY_LEN) else { continue };
        if body.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-') {
            if let Ok(s) = std::str::from_utf8(&window[at..from + SECRET_BODY_LEN]) {
                out.add_secret(s.to_string());
            }
        }
    }
}

/// Client id and secret candidates found in the bytes of `reader`.
pub fn scan<R: Read>(mut reader: R) -> std::io::Result<Candidates> {
    let mut out = Candidates::default();
    let mut chunk = vec![0u8; CHUNK];
    let mut carry: Vec<u8> = Vec::new();
    let mut first = true;
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let mut window = std::mem::take(&mut carry);
        window.extend_from_slice(&chunk[..n]);
        scan_slice(&window, first, &mut out);
        first = false;
        carry = window[window.len().saturating_sub(OVERLAP)..].to_vec();
    }
    Ok(out)
}

/// The first accepted id x secret pair, trying at most `MAX_PAIRS`.
pub fn pick_pair(c: &Candidates, mut accepts: impl FnMut(&str, &str) -> bool) -> Option<Client> {
    c.ids
        .iter()
        .flat_map(|i| c.secrets.iter().map(move |s| (i, s)))
        .take(MAX_PAIRS)
        .find(|(i, s)| accepts(i, s))
        .map(|(i, s)| (i.clone(), s.clone()))
}

fn both_set(id: &str, secret: &str) -> Option<Client> {
    (!id.trim().is_empty() && !secret.trim().is_empty()).then(|| (id.trim().to_string(), secret.trim().to_string()))
}

/// The client set by the user: the saved config first, then the environment.
pub fn configured(cfg_id: &str, cfg_secret: &str, env: impl Fn(&str) -> Option<String>) -> Option<Client> {
    both_set(cfg_id, cfg_secret)
        .or_else(|| both_set(&env(ENV_CLIENT_ID).unwrap_or_default(), &env(ENV_CLIENT_SECRET).unwrap_or_default()))
}

/// `configured` against the real environment.
pub fn configured_from_env(cfg_id: &str, cfg_secret: &str) -> Option<Client> {
    configured(cfg_id, cfg_secret, |k| std::env::var(k).ok())
}

/// Detects the Antigravity client from its language server, validating each
/// pair with `accepts(id, secret, refresh_token)`.
pub fn detect<R: Read>(
    binary: Result<R, String>,
    refresh_token: Result<String, String>,
    mut accepts: impl FnMut(&str, &str, &str) -> bool,
) -> Result<Client, String> {
    let fail = |why: &str| format!("{} ({why})", not_found_msg());
    let binary = binary.map_err(|e| fail(&e))?;
    let refresh_token = refresh_token.map_err(|e| fail(&e))?;
    let candidates = scan(binary).map_err(|e| fail(&tf("oauth.binary_unreadable", &[("err", &e.to_string())])))?;
    if candidates.ids.is_empty() || candidates.secrets.is_empty() {
        return Err(fail(&t("oauth.binary_has_no_client")));
    }
    pick_pair(&candidates, |i, s| accepts(i, s, &refresh_token))
        .ok_or_else(|| fail(&t("oauth.no_pair_accepted")))
}

fn language_server_path() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("Programs/Antigravity/resources/bin/language_server.exe"))
}

/// Detection against this machine: the installed language server and the IDE's stored session.
pub fn detect_from_machine() -> Result<Client, String> {
    let binary = language_server_path()
        .ok_or_else(|| t("oauth.no_local_folder"))
        .and_then(|p| std::fs::File::open(p).map_err(|_| t("oauth.antigravity_not_installed")));
    let refresh_token = crate::window_starter::ide_refresh_token();
    detect(binary, refresh_token, |id, secret, refresh_token| {
        validates_pair(id, secret, refresh_token, crate::oauth_api::refresh_single)
    })
}

/// A pair is valid only when refreshing the IDE token with that pair alone
/// succeeds and the token comes back issued to the same client id.
pub fn validates_pair(
    id: &str,
    secret: &str,
    refresh_token: &str,
    refresh: impl Fn(&crate::models::OAuthTokens, &str, &str) -> Result<crate::models::OAuthTokens, String>,
) -> bool {
    let tokens = crate::models::OAuthTokens {
        access_token: String::new(),
        refresh_token: Some(refresh_token.to_string()),
        expires_at: None,
        project_id: None,
        issued_client_id: None,
    };
    refresh(&tokens, id, secret).is_ok_and(|t| t.issued_client_id.as_deref() == Some(id))
}

/// Whether a sync error says Google rejects the saved client.
pub fn is_stale_client_error(err: &str) -> bool {
    err == crate::oauth_api::stale_client_msg() || err.contains("[invalid_client]") || err.contains("[unauthorized_client]")
}

/// Self-healing: clear the saved client and detect again, but only when a
/// client is saved, the error says it is stale, and this run has not tried yet.
pub fn should_redetect(has_client: bool, err: &str, already_redetected: bool) -> bool {
    has_client && !already_redetected && is_stale_client_error(err)
}

/// The one id and one secret of a scan, when it is unambiguous.
pub fn unique_pair(c: &Candidates) -> Option<Client> {
    match (c.ids.as_slice(), c.secrets.as_slice()) {
        ([id], [secret]) => Some((id.clone(), secret.clone())),
        _ => None,
    }
}

fn legacy_bundle_files() -> Vec<PathBuf> {
    let Some(dir) = dirs::data_dir().and_then(|d| Some(d.parent()?.join("npm/node_modules/@google/gemini-cli/bundle")))
    else {
        return Vec::new();
    };
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "js"))
                .collect()
        })
        .unwrap_or_default()
}

/// The legacy Gemini CLI client from the local `@google/gemini-cli` bundle.
pub fn legacy_client() -> Option<Client> {
    static LEGACY: OnceLock<Option<Client>> = OnceLock::new();
    LEGACY
        .get_or_init(|| {
            let mut all = Candidates::default();
            for path in legacy_bundle_files() {
                if let Some(c) = std::fs::File::open(path).ok().and_then(|f| scan(f).ok()) {
                    all.merge(c);
                }
            }
            unique_pair(&all)
        })
        .clone()
}

/// Clients to try when refreshing a token, in order. A token issued to the
/// legacy client tries it first; any other tries the current client, then the
/// legacy one when this machine has it.
pub fn refresh_candidates(issued_to: Option<&str>, current: (&str, &str), legacy: Option<Client>) -> Vec<Client> {
    let current = (current.0.to_string(), current.1.to_string());
    match legacy {
        Some(l) if issued_to == Some(l.0.as_str()) => vec![l, current],
        Some(l) => vec![current, l],
        None => vec![current],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn id(n: u32) -> String {
        format!("{}-{}{n:02}.apps.googleusercontent.com", 100_000_000_000u64 + n as u64, "a".repeat(30))
    }

    fn secret(n: u32) -> String {
        format!("GOCSPX-{}{n:02}", "b".repeat(26))
    }

    fn blob(parts: &[String]) -> Vec<u8> {
        let mut v = b"\0\x01junk ".to_vec();
        for p in parts {
            v.extend_from_slice(p.as_bytes());
            v.extend_from_slice(b"\0noise\x7f");
        }
        v
    }

    #[test]
    fn extracts_every_distinct_id_and_secret() {
        let bytes = blob(&[id(1), secret(1), id(2), id(1), secret(2)]);
        let c = scan(Cursor::new(bytes)).unwrap();
        assert_eq!(c.ids, [id(1), id(2)]);
        assert_eq!(c.secrets, [secret(1), secret(2)]);
    }

    #[test]
    fn ignores_malformed_candidates() {
        let short_digits = format!("12345-{}.apps.googleusercontent.com", "a".repeat(32));
        let upper = format!("123456789-{}.apps.googleusercontent.com", "A".repeat(32));
        let short_secret = format!("GOCSPX-{}", "c".repeat(10));
        let c = scan(Cursor::new(blob(&[short_digits, upper, short_secret]))).unwrap();
        assert_eq!(c, Candidates::default());
    }

    #[test]
    fn finds_a_match_split_across_chunks() {
        let mut bytes = vec![b'x'; CHUNK - 40];
        bytes.extend_from_slice(id(7).as_bytes());
        bytes.extend_from_slice(b" ");
        bytes.extend_from_slice(secret(7).as_bytes());
        let c = scan(Cursor::new(bytes)).unwrap();
        assert_eq!(c.ids, [id(7)]);
        assert_eq!(c.secrets, [secret(7)]);
    }

    #[test]
    fn only_the_accepted_pair_is_chosen() {
        let c = Candidates { ids: vec![id(1), id(2), id(3)], secrets: vec![secret(1), secret(2), secret(3)] };
        let picked = pick_pair(&c, |i, s| i == id(2) && s == secret(3));
        assert_eq!(picked, Some((id(2), secret(3))));
        assert_eq!(pick_pair(&c, |_, _| false), None);
    }

    #[test]
    fn at_most_25_pairs_are_tried() {
        let c = Candidates { ids: (0..10).map(id).collect(), secrets: (0..10).map(secret).collect() };
        let mut tried = 0;
        assert_eq!(
            pick_pair(&c, |_, _| {
                tried += 1;
                false
            }),
            None
        );
        assert_eq!(tried, 25);
    }

    #[test]
    fn config_beats_env() {
        let env = |k: &str| Some(format!("env-{k}"));
        assert_eq!(configured("cid", "sec", env), Some(("cid".into(), "sec".into())));
        let env_pair = (format!("env-{ENV_CLIENT_ID}"), format!("env-{ENV_CLIENT_SECRET}"));
        assert_eq!(configured("", "", env), Some(env_pair));
        assert_eq!(configured("cid", "", |_| None), None);
        assert_eq!(configured("", "", |_| None), None);
    }

    #[test]
    fn detection_accepts_only_the_pair_the_check_accepts() {
        let bytes = blob(&[id(1), id(2), secret(1), secret(2)]);
        let got = detect(Ok(Cursor::new(bytes)), Ok("rt".into()), |i, s, rt| {
            rt == "rt" && i == id(2) && s == secret(1)
        });
        assert_eq!(got, Ok((id(2), secret(1))));
    }

    #[test]
    fn detection_errors_are_clear() {
        let none = |_: &str, _: &str, _: &str| false;
        let err =
            detect::<Cursor<Vec<u8>>>(Err("Antigravity no está instalado".into()), Ok("rt".into()), none).unwrap_err();
        assert!(err.starts_with(&not_found_msg()) && err.contains("no está instalado"));
        let err = detect(Ok(Cursor::new(blob(&[id(1), secret(1)]))), Err("sin sesión".into()), none).unwrap_err();
        assert!(err.starts_with(&not_found_msg()) && err.contains("sin sesión"));
        let err = detect(Ok(Cursor::new(b"nothing".to_vec())), Ok("rt".into()), none).unwrap_err();
        assert!(err.starts_with(&not_found_msg()));
        let err = detect(Ok(Cursor::new(blob(&[id(1), secret(1)]))), Ok("rt".into()), none).unwrap_err();
        assert!(err.contains(&t("oauth.no_pair_accepted")));
    }

    #[test]
    fn legacy_client_needs_exactly_one_id_and_one_secret() {
        let one = Candidates { ids: vec![id(1)], secrets: vec![secret(1)] };
        assert_eq!(unique_pair(&one), Some((id(1), secret(1))));
        let two = Candidates { ids: vec![id(1), id(2)], secrets: vec![secret(1)] };
        assert_eq!(unique_pair(&two), None);
        assert_eq!(unique_pair(&Candidates::default()), None);
    }

    #[test]
    fn token_issued_to_the_legacy_client_tries_it_first() {
        let legacy = Some((id(9), secret(9)));
        let cur = (id(1), secret(1));
        let order = refresh_candidates(Some(&id(9)), (&cur.0, &cur.1), legacy.clone());
        assert_eq!(order, [(id(9), secret(9)), cur.clone()]);
        let order = refresh_candidates(Some(&id(1)), (&cur.0, &cur.1), legacy);
        assert_eq!(order, [cur.clone(), (id(9), secret(9))]);
        assert_eq!(refresh_candidates(Some(&id(9)), (&cur.0, &cur.1), None), [cur]);
    }

    #[test]
    fn stale_result_with_a_saved_client_clears_and_redetects_once() {
        let stale = crate::oauth_api::stale_client_msg();
        assert!(should_redetect(true, &stale, false));
        assert!(!should_redetect(true, &stale, true), "second stale result must not loop");
        assert!(!should_redetect(false, &stale, false), "nothing saved, nothing to clear");
    }

    #[test]
    fn refresh_rejections_of_the_client_count_as_stale() {
        for code in ["invalid_client", "unauthorized_client"] {
            let err = tf("oauth.refresh_failed", &[("err", &format!("status code 401 [{code}]"))]);
            assert!(should_redetect(true, &err, false), "{code}");
        }
    }

    #[test]
    fn ordinary_errors_never_clear_the_client() {
        for err in [
            "HTTP 503: backend unavailable".to_string(),
            tf("oauth.refresh_failed", &[("err", "network unreachable")]),
            tf("oauth.refresh_failed", &[("err", "status code 400 [invalid_grant]")]),
            crate::oauth_api::no_quota_data_msg(),
        ] {
            assert!(!should_redetect(true, &err, false), "{err}");
        }
    }

    #[test]
    fn a_fallback_success_for_another_pair_is_not_accepted() {
        let tokens_for = |issued: &str| crate::models::OAuthTokens {
            access_token: "a".into(),
            refresh_token: Some("rt".into()),
            expires_at: None,
            project_id: None,
            issued_client_id: Some(issued.to_string()),
        };
        // The refresh "succeeds" but through a different client than the candidate.
        let via_other = |_: &crate::models::OAuthTokens, _: &str, _: &str| Ok(tokens_for(&id(9)));
        assert!(!validates_pair(&id(1), &secret(1), "rt", via_other));
        let same = |_: &crate::models::OAuthTokens, i: &str, _: &str| Ok(tokens_for(i));
        assert!(validates_pair(&id(1), &secret(1), "rt", same));
        let failing = |_: &crate::models::OAuthTokens, _: &str, _: &str| Err("x".to_string());
        assert!(!validates_pair(&id(1), &secret(1), "rt", failing));
    }
}
