use crate::i18n::{t, tf};
use crate::models::{
    Account, AuthMode, OAuthTokens, QuotaBucket,
};
use crate::oauth_client;
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration as StdDuration;

const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";

const CLOUDCODE_HOSTS: [&str; 2] = [
    "https://daily-cloudcode-pa.googleapis.com/v1internal",
    "https://cloudcode-pa.googleapis.com/v1internal",
];

const QUOTA_SUMMARY_HOST: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";

const ANTIGRAVITY_USER_AGENTS: [&str; 2] = [
    "antigravity/acp/1.3.0",
    "antigravity/hub/2.24.0",
];

pub fn stale_client_msg() -> String {
    t("oauth.stale_client")
}
pub fn no_quota_data_msg() -> String {
    t("oauth.no_quota_data")
}

/// Formats a Google API error body as `HTTP <code> [REASON]: <first sentence>`.
pub fn google_error_message(status: u16, body: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let err = parsed.as_ref().and_then(|v| v.get("error"));
    let reason = err
        .and_then(|e| e.get("details"))
        .and_then(|d| d.as_array())
        .and_then(|d| d.iter().find_map(|x| x.get("reason").and_then(|r| r.as_str())));
    let message = err
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
        .unwrap_or(body)
        .trim();
    let first_sentence = match message.find(". ") {
        Some(i) => &message[..=i],
        None => message,
    };
    let short: String = first_sentence.chars().take(160).collect();
    match reason {
        Some(r) => format!("HTTP {} {}: {}", status, r, short),
        None => format!("HTTP {}: {}", status, short),
    }
}

/// Returns the re-link message when `loadCodeAssist` reports the OAuth client as unsupported.
pub fn unsupported_client_reason(load: &Value) -> Option<String> {
    let tiers = load.get("ineligibleTiers")?.as_array()?;
    tiers
        .iter()
        .any(|t| t.get("reasonCode").and_then(|c| c.as_str()) == Some("UNSUPPORTED_CLIENT"))
        .then(stale_client_msg)
}

/// A fetch that produced no bucket at all is a failure, never a silent 100%.
/// `antigravity_id` is the Antigravity client the app currently uses.
pub fn require_quota_data(
    res: QuotaFetchResult,
    last_err: Option<String>,
    antigravity_id: &str,
) -> Result<QuotaFetchResult, String> {
    let has_any = res.quota_5h.is_some()
        || res.quota_weekly.is_some()
        || res.quota_3p_5h.is_some()
        || res.quota_3p_weekly.is_some()
        || res.quota_argon_weekly.is_some();
    if has_any {
        return Ok(res);
    }
    // Google rejects tokens issued to the Gemini CLI client (UNSUPPORTED_CLIENT, verified 2026-11-24).
    if res.updated_tokens.issued_client_id.as_deref().is_some_and(|id| id != antigravity_id) {
        return Err(stale_client_msg());
    }
    Err(last_err.unwrap_or_else(no_quota_data_msg))
}

fn project_id_from_load(val: &Value) -> Option<String> {
    let proj = val.get("cloudaicompanionProject")?;
    proj.as_str()
        .or_else(|| proj.get("id").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// POSTs JSON to a Cloud Code endpoint; on failure records a readable error and returns None.
fn post_cloudcode(
    url: &str,
    auth_header: &str,
    user_agent: &str,
    body: &Value,
    last_err: &mut Option<String>,
) -> Option<Value> {
    let result = ureq::post(url)
        .set("Authorization", auth_header)
        .set("Content-Type", "application/json")
        .set("User-Agent", user_agent)
        .send_json(body.clone());
    match result {
        Ok(resp) => match resp.into_json::<Value>() {
            Ok(val) => Some(val),
            Err(e) => {
                *last_err = Some(tf("oauth.invalid_response", &[("err", &e.to_string())]));
                None
            }
        },
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            *last_err = Some(google_error_message(code, &body));
            None
        }
        Err(e) => {
            *last_err = Some(tf("oauth.network_error", &[("err", &e.to_string())]));
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuotaFetchResult {
    pub updated_tokens: OAuthTokens,
    pub tier: Option<String>,
    pub quota_5h: Option<QuotaBucket>,
    pub quota_weekly: Option<QuotaBucket>,
    pub quota_3p_5h: Option<QuotaBucket>,
    pub quota_3p_weekly: Option<QuotaBucket>,
    pub quota_argon_weekly: Option<QuotaBucket>,
}

pub fn run_browser_oauth_flow(
    client_id: &str,
    client_secret: &str,
    existing_count: usize,
) -> Result<Account, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| tf("oauth.open_port_failed", &[("err", &e.to_string())]))?;
    let port = listener
        .local_addr()
        .map_err(|e| tf("oauth.read_port_failed", &[("err", &e.to_string())]))?
        .port();

    let redirect_uri = format!("http://127.0.0.1:{}/oauth2callback", port);
    let scopes = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile";

    let auth_url = format!(
        "{}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt={}",
        GOOGLE_AUTH_URL,
        urlencoding::encode(client_id),
        urlencoding::encode(&redirect_uri),
        urlencoding::encode(scopes),
        urlencoding::encode("select_account consent")
    );

    open::that(&auth_url)
        .map_err(|e| tf("oauth.open_browser_failed", &[("err", &e.to_string())]))?;

    listener
        .set_nonblocking(false)
        .map_err(|e| tf("oauth.socket_failed", &[("err", &e.to_string())]))?;

    let (mut stream, _) = listener
        .accept()
        .map_err(|e| tf("oauth.login_timeout", &[("err", &e.to_string())]))?;
    let _ = stream.set_read_timeout(Some(StdDuration::from_secs(30)));

    let mut buffer = [0u8; 4096];
    let bytes_read = stream
        .read(&mut buffer)
        .map_err(|e| tf("oauth.callback_failed", &[("err", &e.to_string())]))?;
    let request_str = String::from_utf8_lossy(&buffer[..bytes_read]);

    let first_line = request_str.lines().next().unwrap_or("");
    let code = extract_query_param(first_line, "code").ok_or_else(|| {
        let err = extract_query_param(first_line, "error")
            .unwrap_or_else(|| t("oauth.authorization_cancelled"));
        tf("oauth.no_code", &[("reason", &err)])
    })?;

    let html_body = r#"<!DOCTYPE html>
<html lang="{lang}">
<head>
<meta charset="utf-8"/>
<title>{title}</title>
<style>
  body { background: #0b0b0d; color: #f2f2f5; font-family: 'Segoe UI', system-ui, sans-serif; display: flex; align-items: center; justify-content: center; height: 100vh; margin: 0; }
  .card { background: #111114; border: 1px solid #1f1f24; border-radius: 10px; padding: 28px 36px; text-align: center; max-width: 380px; }
  .badge { display: inline-block; background: #14261c; color: #4ade80; border-radius: 6px; padding: 4px 12px; font-weight: 600; font-size: 12px; margin-bottom: 12px; }
  h2 { margin: 6px 0 8px; font-size: 18px; font-weight: 600; }
  p { color: #8a8a94; font-size: 13px; line-height: 1.5; margin: 0; }
</style>
</head>
<body>
  <div class="card">
    <div class="badge">{badge}</div>
    <h2>{heading}</h2>
    <p>{body}</p>
  </div>
</body>
</html>"#
        .replace("{lang}", &t("oauth.page_lang"))
        .replace("{title}", &t("oauth.page_title"))
        .replace("{badge}", &t("oauth.page_badge"))
        .replace("{heading}", &t("oauth.page_heading"))
        .replace("{body}", &t("oauth.page_body"));

    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html_body.len(),
        html_body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();

    let token_body = format!(
        "code={}&client_id={}&client_secret={}&redirect_uri={}&grant_type=authorization_code",
        urlencoding::encode(&code),
        urlencoding::encode(client_id),
        urlencoding::encode(client_secret),
        urlencoding::encode(&redirect_uri),
    );

    let token_resp: Value = ureq::post(GOOGLE_TOKEN_URL)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(&token_body)
        .map_err(|e| tf("oauth.exchange_failed", &[("err", &e.to_string())]))?
        .into_json()
        .map_err(|e| tf("oauth.invalid_token_response", &[("err", &e.to_string())]))?;

    let access_token = token_resp["access_token"]
        .as_str()
        .ok_or_else(|| t("oauth.no_access_token"))?
        .to_string();
    let refresh_token = token_resp["refresh_token"].as_str().map(|s| s.to_string());
    let expires_in = token_resp["expires_in"].as_i64().unwrap_or(3500);
    let expires_at = Some(Utc::now() + Duration::seconds(expires_in));

    let tokens = OAuthTokens {
        access_token: access_token.clone(),
        refresh_token,
        expires_at,
        project_id: None,
        issued_client_id: Some(client_id.to_string()),
    };

    let (email, display_name) = fetch_google_userinfo(&access_token).unwrap_or_else(|_| {
        (
            format!("account{}@example.com", existing_count + 1),
            tf("oauth.default_cli_alias", &[("n", &(existing_count + 1).to_string())]),
        )
    });

    let alias = if display_name.trim().is_empty() {
        email.split('@').next().map_or_else(|| t("oauth.default_word"), str::to_string)
    } else {
        display_name
    };

    let mut account = Account {
        id: format!("oauth_{}", Utc::now().timestamp_millis()),
        alias,
        email,
        tier: "AI Pro".to_string(),
        auth_mode: AuthMode::OAuth,
        oauth_tokens: Some(tokens.clone()),
        quota_5h: QuotaBucket::new_5h(100.0, None),
        quota_weekly: QuotaBucket::new_weekly(100.0, None),
        quota_3p_5h: None,
        quota_3p_weekly: None,
        quota_argon_weekly: None,
        last_sync: Some(Utc::now()),
        last_error: None,
        is_syncing: false,
        active_in_use: false,
    };

    match fetch_account_quota(&tokens, client_id, client_secret) {
        Ok(res) => {
            apply_quota_result(&mut account, res);
        }
        Err(err) => {
            account.last_error = Some(err);
        }
    }

    Ok(account)
}

pub fn import_from_gemini_cli_creds(
    client_id: &str,
    client_secret: &str,
    existing_count: usize,
) -> Result<Account, String> {
    let home = dirs::home_dir().ok_or_else(|| t("oauth.no_home"))?;
    let creds_path = home.join(".gemini").join("oauth_creds.json");
    if !creds_path.exists() {
        return Err(tf("oauth.creds_not_found", &[("path", &creds_path.display().to_string())]));
    }

    let raw = std::fs::read_to_string(&creds_path)
        .map_err(|e| tf("oauth.creds_read_failed", &[("err", &e.to_string())]))?;
    let val: Value = serde_json::from_str(&raw)
        .map_err(|e| tf("oauth.creds_bad_format", &[("err", &e.to_string())]))?;

    let access_token = val["access_token"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let refresh_token = val["refresh_token"].as_str().map(|s| s.to_string());
    if access_token.is_empty() && refresh_token.is_none() {
        return Err(t("oauth.creds_no_tokens"));
    }

    let expiry_ms = val["expiry_date"].as_i64();
    let expires_at = expiry_ms.and_then(DateTime::from_timestamp_millis);

    let (legacy_id, _) =
        oauth_client::legacy_client().ok_or_else(oauth_client::legacy_unavailable_msg)?;
    let mut tokens = OAuthTokens {
        access_token,
        refresh_token,
        expires_at,
        project_id: None,
        issued_client_id: Some(legacy_id),
    };

    tokens = ensure_fresh_token(&tokens, client_id, client_secret)?;

    let (email, display_name) =
        fetch_google_userinfo(&tokens.access_token).unwrap_or_else(|_| {
            (
                format!("gemini.cli.{}@example.com", existing_count + 1),
                format!("CLI #{}", existing_count + 1),
            )
        });

    let mut account = Account {
        id: format!("cli_{}", Utc::now().timestamp_millis()),
        alias: if display_name.is_empty() {
            email.clone()
        } else {
            display_name
        },
        email,
        tier: "AI Pro".to_string(),
        auth_mode: AuthMode::OAuth,
        oauth_tokens: Some(tokens.clone()),
        quota_5h: QuotaBucket::new_5h(100.0, None),
        quota_weekly: QuotaBucket::new_weekly(100.0, None),
        quota_3p_5h: None,
        quota_3p_weekly: None,
        quota_argon_weekly: None,
        last_sync: Some(Utc::now()),
        last_error: None,
        is_syncing: false,
        active_in_use: false,
    };

    match fetch_account_quota(&tokens, client_id, client_secret) {
        Ok(res) => apply_quota_result(&mut account, res),
        Err(e) => account.last_error = Some(e),
    }

    Ok(account)
}

pub fn diagnose_first_oauth_account(
    tokens: &OAuthTokens,
    client_id: &str,
    client_secret: &str,
) {
    println!("--- DIAGNOSTICO DE CUOTA OAUTH ---");
    let refreshed = match ensure_fresh_token(tokens, client_id, client_secret) {
        Ok(t) => {
            println!("Token refresh: OK (issued_client_id: {:?})", t.issued_client_id);
            t
        }
        Err(e) => {
            println!("Token refresh ERROR: {}", e);
            return;
        }
    };
    let auth_header = format!("Bearer {}", refreshed.access_token);

    if let Ok(resp) = ureq::get(&format!(
        "https://oauth2.googleapis.com/tokeninfo?access_token={}",
        refreshed.access_token
    ))
    .call()
    {
        println!(
            "[tokeninfo] -> {}",
            resp.into_string().unwrap_or_default()
        );
    }

    let uas = [
        "GeminiCLI/0.35.0 (win32; x64)",
        "GeminiCLI/1.0.0 (win32; x64)",
        "CloudCode/2.30.0",
        "antigravity/1.4.1 (win32; x64)",
    ];

    for ua in uas {
        for ep in ["retrieveUserQuota", "retrieveUserQuotaSummary", "fetchAvailableModels"] {
            for host in CLOUDCODE_HOSTS {
                let url = format!("{}:{}", host, ep);
                match ureq::post(&url)
                    .set("Authorization", &auth_header)
                    .set("Content-Type", "application/json")
                    .set("User-Agent", ua)
                    .send_json(json!({}))
                {
                    Ok(resp) => println!("[{} {} ua={} empty] HTTP {} -> {}", host, ep, ua, resp.status(), resp.into_string().unwrap_or_default()),
                    Err(ureq::Error::Status(code, resp)) => println!("[{} {} ua={} empty] HTTP ERR {} -> {}", host, ep, ua, code, resp.into_string().unwrap_or_default()),
                    Err(e) => println!("[{} {} ua={} empty] ERR -> {}", host, ep, ua, e),
                }
            }
        }
    }
}

pub fn apply_quota_result(account: &mut Account, res: QuotaFetchResult) {
    account.oauth_tokens = Some(res.updated_tokens);
    if let Some(t) = res.tier {
        if !t.is_empty() {
            account.tier = t;
        }
    }
    let now = Utc::now();
    let merge = |current: Option<&QuotaBucket>, newer: QuotaBucket| match current {
        Some(current) => current.merged_with(newer, now),
        None => newer,
    };
    if let Some(q5) = res.quota_5h {
        account.quota_5h = merge(Some(&account.quota_5h), q5);
    }
    if let Some(qw) = res.quota_weekly {
        account.quota_weekly = merge(Some(&account.quota_weekly), qw);
    }
    if let Some(q) = res.quota_3p_5h {
        account.quota_3p_5h = Some(merge(account.quota_3p_5h.as_ref(), q));
    }
    if let Some(q) = res.quota_3p_weekly {
        account.quota_3p_weekly = Some(merge(account.quota_3p_weekly.as_ref(), q));
    }
    if let Some(q) = res.quota_argon_weekly {
        account.quota_argon_weekly = Some(merge(account.quota_argon_weekly.as_ref(), q));
    }
    account.last_sync = Some(now);
    account.last_error = None;
}

/// `tokens` with an access token valid for at least `min_validity`.
pub fn fresh_tokens(
    tokens: &OAuthTokens,
    client_id: &str,
    client_secret: &str,
    min_validity: Duration,
) -> Result<OAuthTokens, String> {
    refresh_unless_valid_for(tokens, client_id, client_secret, min_validity)
}

fn ensure_fresh_token(
    tokens: &OAuthTokens,
    client_id: &str,
    client_secret: &str,
) -> Result<OAuthTokens, String> {
    refresh_unless_valid_for(tokens, client_id, client_secret, Duration::seconds(90))
}

fn refresh_unless_valid_for(
    tokens: &OAuthTokens,
    client_id: &str,
    client_secret: &str,
    min_validity: Duration,
) -> Result<OAuthTokens, String> {
    let needs_refresh = tokens.access_token.is_empty()
        || tokens
            .expires_at
            .map(|exp| Utc::now() + min_validity >= exp)
            .unwrap_or(false);

    if !needs_refresh {
        return Ok(tokens.clone());
    }

    let refresh_tok = match &tokens.refresh_token {
        Some(r) if !r.is_empty() => r,
        _ => {
            if !tokens.access_token.is_empty() {
                return Ok(tokens.clone());
            }
            return Err(t("oauth.token_expired"));
        }
    };

    // Tokens created with the legacy Gemini CLI client refresh with it first.
    let candidates = oauth_client::refresh_candidates(
        tokens.issued_client_id.as_deref(),
        (client_id, client_secret),
        oauth_client::legacy_client(),
    );
    refresh_with_candidates(tokens, refresh_tok, &candidates)
}

/// Refreshes with exactly one client pair and no fallback: the token comes back
/// issued to `client_id` or the call fails.
pub fn refresh_single(tokens: &OAuthTokens, client_id: &str, client_secret: &str) -> Result<OAuthTokens, String> {
    let refresh_tok = tokens
        .refresh_token
        .as_deref()
        .filter(|r| !r.is_empty())
        .ok_or_else(|| t("oauth.token_expired"))?;
    refresh_with_candidates(tokens, refresh_tok, &[(client_id.to_string(), client_secret.to_string())])
}

/// The OAuth `error` code of a Google token-endpoint failure body, if any.
fn oauth_error_code(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let code = v.get("error")?.as_str()?;
    code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_').then(|| code.to_string())
}

fn refresh_with_candidates(
    tokens: &OAuthTokens,
    refresh_tok: &str,
    candidates: &[(String, String)],
) -> Result<OAuthTokens, String> {
    let mut last_err = t("oauth.refresh_failed_generic");
    for (cid, csecret) in candidates.iter().map(|(i, s)| (i.as_str(), s.as_str())) {
        let body = format!(
            "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
            urlencoding::encode(cid),
            urlencoding::encode(csecret),
            urlencoding::encode(refresh_tok),
        );

        match ureq::post(GOOGLE_TOKEN_URL)
            .set("Content-Type", "application/x-www-form-urlencoded")
            .send_string(&body)
        {
            Ok(resp) => {
                if let Ok(json_val) = resp.into_json::<Value>() {
                    if let Some(new_access) = json_val["access_token"].as_str() {
                        let expires_in = json_val["expires_in"].as_i64().unwrap_or(3500);
                        return Ok(OAuthTokens {
                            access_token: new_access.to_string(),
                            refresh_token: tokens.refresh_token.clone(),
                            expires_at: Some(Utc::now() + Duration::seconds(expires_in)),
                            project_id: tokens.project_id.clone(),
                            issued_client_id: Some(cid.to_string()),
                        });
                    }
                }
            }
            Err(e) => {
                let mut detail = e.to_string();
                if let ureq::Error::Status(_, resp) = e {
                    if let Some(code) = resp.into_string().ok().and_then(|b| oauth_error_code(&b)) {
                        detail = format!("{detail} [{code}]");
                    }
                }
                last_err = tf("oauth.refresh_failed", &[("err", &detail)]);
            }
        }
    }

    Err(last_err)
}

fn fetch_google_userinfo(access_token: &str) -> Result<(String, String), String> {
    let resp: Value = ureq::get(GOOGLE_USERINFO_URL)
        .set("Authorization", &format!("Bearer {}", access_token))
        .call()
        .map_err(|e| tf("oauth.profile_failed", &[("err", &e.to_string())]))?
        .into_json()
        .map_err(|e| tf("oauth.userinfo_invalid", &[("err", &e.to_string())]))?;

    let email = resp["email"].as_str().unwrap_or("").to_string();
    let name = resp["given_name"]
        .as_str()
        .or_else(|| resp["name"].as_str())
        .unwrap_or("")
        .to_string();
    Ok((email, name))
}

/// Queries both `daily-cloudcode-pa.googleapis.com` and `cloudcode-pa.googleapis.com`
/// with modern Antigravity ACP/Hub User-Agent strings so both Antigravity (`Gemini Models`
/// and `Claude & GPT models`) and Gemini CLI buckets are fetched accurately.
pub fn fetch_account_quota(
    tokens: &OAuthTokens,
    client_id: &str,
    client_secret: &str,
) -> Result<QuotaFetchResult, String> {
    let mut updated_tokens = ensure_fresh_token(tokens, client_id, client_secret)?;
    let auth_header = format!("Bearer {}", updated_tokens.access_token);

    let mut detected_tier: Option<String> = None;

    // 1. Discover companion project & subscription tier via loadCodeAssist
    let load_payload = json!({
        "metadata": {
            "ideType": "ANTIGRAVITY",
            "platform": "WINDOWS_AMD64",
            "pluginType": "GEMINI"
        }
    });

    let mut last_err: Option<String> = None;
    let mut stale_client: Option<String> = None;
    let mut load_found_project = false;

    for host in CLOUDCODE_HOSTS {
        let load_url = format!("{}:loadCodeAssist", host);
        let Some(val) = post_cloudcode(
            &load_url,
            &auth_header,
            ANTIGRAVITY_USER_AGENTS[0],
            &load_payload,
            &mut last_err,
        ) else {
            continue;
        };
        if stale_client.is_none() {
            stale_client = unsupported_client_reason(&val);
        }
        if let Some(pid) = project_id_from_load(&val) {
            updated_tokens.project_id = Some(pid);
            load_found_project = true;
        }
        if detected_tier.is_none() {
            detected_tier = extract_tier_name(&val);
        }
        if load_found_project {
            break;
        }
    }

    if !load_found_project {
        if let Some(reason) = stale_client {
            return Err(reason);
        }
    }

    let project_body = match &updated_tokens.project_id {
        Some(pid) if !pid.is_empty() => json!({ "project": pid }),
        _ => json!({}),
    };

    let mut quota_5h: Option<QuotaBucket> = None;
    let mut quota_weekly: Option<QuotaBucket> = None;
    let mut quota_3p_5h: Option<QuotaBucket> = None;
    let mut quota_3p_weekly: Option<QuotaBucket> = None;
    let mut quota_argon_weekly: Option<QuotaBucket> = None;

    // 2. retrieveUserQuotaSummary on daily-cloudcode-pa only. Verified 2026-11-24 on 7 accounts:
    //    daily returns the account's real 5h/weekly usage, while cloudcode-pa returns an identical
    //    100% placeholder for every account. Per-model endpoints (retrieveUserQuota,
    //    fetchAvailableModels) only approximate these pools, so a failure here surfaces as an error.
    let summary_url = format!("{}:retrieveUserQuotaSummary", QUOTA_SUMMARY_HOST);
    'summary: for ua in ANTIGRAVITY_USER_AGENTS {
        for body_candidate in [&project_body, &json!({})] {
            if let Some(val) =
                post_cloudcode(&summary_url, &auth_header, ua, body_candidate, &mut last_err)
            {
                parse_quota_buckets_from_json(
                    &val,
                    &mut quota_5h,
                    &mut quota_weekly,
                    &mut quota_3p_5h,
                    &mut quota_3p_weekly,
                    &mut quota_argon_weekly,
                );
            }
            if quota_5h.is_some() && quota_weekly.is_some() {
                break 'summary;
            }
        }
    }

    // If Argon weekly was returned but standard Gemini weekly wasn't, use Argon weekly as Gemini weekly
    if quota_weekly.is_none() && quota_argon_weekly.is_some() {
        quota_weekly = quota_argon_weekly.clone();
    }

    require_quota_data(
        QuotaFetchResult {
            updated_tokens,
            tier: detected_tier,
            quota_5h,
            quota_weekly,
            quota_3p_5h,
            quota_3p_weekly,
            quota_argon_weekly,
        },
        last_err,
        client_id,
    )
}

fn extract_tier_name(val: &Value) -> Option<String> {
    let raw = val
        .pointer("/paidTier/name")
        .and_then(|v| v.as_str())
        .or_else(|| val.pointer("/paidTier/id").and_then(|v| v.as_str()))
        .or_else(|| val.pointer("/currentTier/name").and_then(|v| v.as_str()))
        .or_else(|| val.pointer("/currentTier/id").and_then(|v| v.as_str()))?;

    let lower = raw.to_lowercase();
    if lower.contains("ultra") {
        Some("AI Ultra".to_string())
    } else if lower.contains("pro") || lower.contains("standard") || lower.contains("paid") {
        Some("AI Pro".to_string())
    } else if lower.contains("free") {
        Some("Free".to_string())
    } else {
        Some(raw.to_string())
    }
}

pub fn parse_quota_buckets_from_json(
    val: &Value,
    quota_5h: &mut Option<QuotaBucket>,
    quota_weekly: &mut Option<QuotaBucket>,
    quota_3p_5h: &mut Option<QuotaBucket>,
    quota_3p_weekly: &mut Option<QuotaBucket>,
    quota_argon_weekly: &mut Option<QuotaBucket>,
) {
    // Support top-level, `response.*`, or `command.data.*` wrappers
    let roots = [
        Some(val),
        val.get("response"),
        val.pointer("/command/data"),
    ];

    // Tuple of (group_hint, bucket_value)
    let mut all_buckets: Vec<(String, &Value)> = Vec::new();

    for root in roots.into_iter().flatten() {
        if let Some(groups) = root.get("groups").and_then(|g| g.as_array()) {
            for grp in groups {
                let grp_id = grp
                    .get("id")
                    .or_else(|| grp.get("displayName"))
                    .or_else(|| grp.get("display_name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                if let Some(b_arr) = grp.get("buckets").and_then(|b| b.as_array()) {
                    for b in b_arr {
                        all_buckets.push((grp_id.clone(), b));
                    }
                }
            }
        }
        if let Some(b_arr) = root.get("buckets").and_then(|b| b.as_array()) {
            for b in b_arr {
                all_buckets.push((String::new(), b));
            }
        }
    }

    for (grp_hint, b) in all_buckets {
        let id = b
            .get("id")
            .or_else(|| b.get("bucketId"))
            .or_else(|| b.get("bucket_id"))
            .or_else(|| b.get("modelId"))
            .or_else(|| b.get("model_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();

        let display_name = b
            .get("displayName")
            .or_else(|| b.get("display_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();

        let window = b
            .get("window")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();

        let fraction_opt = b
            .get("remainingFraction")
            .or_else(|| b.get("remaining_fraction"))
            .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok())));

        let fraction = match fraction_opt {
            Some(f) => {
                // If backend returns 0..=1 fraction vs 0..=100 percentage
                let pct = if f <= 1.0001 { f * 100.0 } else { f };
                (pct as f32).clamp(0.0, 100.0)
            }
            // Protobuf JSON omits zero-valued fields: no remainingFraction means exhausted.
            None => 0.0,
        };

        // A full bucket has nothing to reset; Google reports "now + window" there, which only adds noise.
        let reset_at = b
            .get("resetTime")
            .or_else(|| b.get("reset_time"))
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .filter(|_| fraction < 99.9);

        let is_3p = id.contains("3p")
            || id.contains("claude")
            || id.contains("sonnet")
            || id.contains("gpt")
            || grp_hint.contains("3p")
            || grp_hint.contains("third")
            || grp_hint.contains("claude")
            || grp_hint.contains("gpt");

        let is_argon = id.contains("argon");

        let is_weekly = id.contains("weekly")
            || id.contains("week")
            || id.contains("wtu")
            || window.contains("week")
            || window == "7d"
            || display_name.contains("weekly")
            || display_name.contains("week");

        let is_5h = id.contains("5h")
            || window.contains("5h")
            || window.contains("5-hour")
            || display_name.contains("5-hour")
            || display_name.contains("five hour")
            || (!is_weekly && (!id.is_empty() || !display_name.is_empty()));

        if is_3p {
            if is_weekly {
                if should_replace_bucket(quota_3p_weekly, fraction) {
                    *quota_3p_weekly = Some(QuotaBucket {
                        remaining_pct: fraction,
                        reset_at,
                        window_hours: 168,
                    });
                }
            } else if is_5h && should_replace_bucket(quota_3p_5h, fraction) {
                *quota_3p_5h = Some(QuotaBucket {
                    remaining_pct: fraction,
                    reset_at,
                    window_hours: 5,
                });
            }
        } else if is_argon && is_weekly {
            *quota_argon_weekly = Some(QuotaBucket {
                remaining_pct: fraction,
                reset_at,
                window_hours: 168,
            });
        } else if is_weekly {
            if quota_weekly.is_none()
                || id == "gemini-weekly"
                || should_replace_bucket(quota_weekly, fraction)
            {
                *quota_weekly = Some(QuotaBucket {
                    remaining_pct: fraction,
                    reset_at,
                    window_hours: 168,
                });
            }
        } else if is_5h
            && (quota_5h.is_none()
                || id == "gemini-5h"
                || should_replace_bucket(quota_5h, fraction))
        {
            *quota_5h = Some(QuotaBucket {
                remaining_pct: fraction,
                reset_at,
                window_hours: 5,
            });
        }
    }
}

/// Prefers buckets that actually report consumption (< 100%) or when no bucket was captured yet.
fn should_replace_bucket(current: &Option<QuotaBucket>, new_pct: f32) -> bool {
    match current {
        None => true,
        Some(existing) => existing.remaining_pct >= 99.9 && new_pct < 99.9,
    }
}

fn extract_query_param(request_line: &str, key: &str) -> Option<String> {
    let path = request_line.split_whitespace().nth(1)?;
    let query = path.split('?').nth(1)?;
    for pair in query.split('&') {
        let mut kv = pair.splitn(2, '=');
        let k = kv.next()?;
        let v = kv.next().unwrap_or("");
        if k == key {
            return urlencoding::decode(v).ok().map(|s| s.into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(pct: f32, reset_at: Option<DateTime<Utc>>, hours: u32) -> QuotaBucket {
        QuotaBucket { remaining_pct: pct, reset_at, window_hours: hours }
    }

    fn fetched(five_h: QuotaBucket, weekly: QuotaBucket) -> QuotaFetchResult {
        QuotaFetchResult {
            updated_tokens: OAuthTokens {
                access_token: "ya29.x".into(),
                refresh_token: Some("1//x".into()),
                expires_at: None,
                project_id: None,
                issued_client_id: None,
            },
            tier: None,
            quota_5h: Some(five_h),
            quota_weekly: Some(weekly),
            quota_3p_5h: None,
            quota_3p_weekly: None,
            quota_argon_weekly: None,
        }
    }

    fn state(acc: &Account) -> (f32, Option<DateTime<Utc>>, f32, Option<DateTime<Utc>>) {
        (acc.quota_5h.remaining_pct, acc.quota_5h.reset_at, acc.quota_weekly.remaining_pct, acc.quota_weekly.reset_at)
    }

    /// Seen on 2026-11-26: consecutive syncs of one account alternate between
    /// a replica that has the new window and one that does not yet.
    #[test]
    fn a_lagging_replica_does_not_undo_a_started_window() {
        let five_h = Utc::now() + Duration::hours(4);
        let week = Utc::now() + Duration::days(6);
        let mut acc = Account::new_manual("a".into(), "a@x.com".into(), "AI Pro".into(), 100.0, None, 100.0, None);
        let fresh = || fetched(bucket(98.99, Some(five_h), 5), bucket(99.0, Some(week), 168));
        let lagging = || fetched(bucket(99.93, None, 5), bucket(99.98, None, 168));

        apply_quota_result(&mut acc, fresh());
        for result in [lagging(), fresh(), lagging()] {
            apply_quota_result(&mut acc, result);
            assert_eq!(state(&acc), (98.99, Some(five_h), 99.0, Some(week)));
        }
    }

    #[test]
    fn within_a_window_the_remaining_quota_only_goes_down() {
        let week = Utc::now() + Duration::days(6);
        let five_h = Utc::now() + Duration::hours(3);
        let mut acc = Account::new_manual("a".into(), "a@x.com".into(), "AI Pro".into(), 100.0, None, 100.0, None);
        let at = |pct: f32| fetched(bucket(58.0, Some(five_h), 5), bucket(pct, Some(week + Duration::seconds(30)), 168));

        apply_quota_result(&mut acc, at(89.0));
        apply_quota_result(&mut acc, at(89.51));
        assert_eq!(acc.quota_weekly.remaining_pct, 89.0);
        apply_quota_result(&mut acc, at(88.2));
        assert_eq!(acc.quota_weekly.remaining_pct, 88.2);
    }

    #[test]
    fn resets_and_new_windows_are_taken_as_they_come() {
        let old_week = Utc::now() + Duration::days(4);
        let new_week = Utc::now() + Duration::days(7);
        let five_h = Utc::now() + Duration::hours(2);
        let mut acc = Account::new_manual("a".into(), "a@x.com".into(), "AI Pro".into(), 100.0, None, 100.0, None);

        apply_quota_result(&mut acc, fetched(bucket(40.0, Some(five_h), 5), bucket(25.0, Some(old_week), 168)));
        // Google resets everything early: exactly 100 and no reset time.
        apply_quota_result(&mut acc, fetched(bucket(100.0, None, 5), bucket(100.0, None, 168)));
        assert_eq!(state(&acc), (100.0, None, 100.0, None));
        // A new window after the reset.
        apply_quota_result(&mut acc, fetched(bucket(97.0, Some(five_h), 5), bucket(99.0, Some(new_week), 168)));
        assert_eq!(state(&acc), (97.0, Some(five_h), 99.0, Some(new_week)));
        // An expired window gives way to whatever Google reports next.
        acc.quota_5h.reset_at = Some(Utc::now() - Duration::minutes(1));
        apply_quota_result(&mut acc, fetched(bucket(99.93, None, 5), bucket(98.0, Some(new_week), 168)));
        assert_eq!((acc.quota_5h.remaining_pct, acc.quota_5h.reset_at), (99.93, None));
    }

    #[test]
    fn test_parse_retrieve_user_quota_summary() {
        let sample = serde_json::json!({
            "response": {
                "groups": [
                    {
                        "id": "gemini-models",
                        "displayName": "Gemini Models",
                        "buckets": [
                            {
                                "id": "gemini-5h",
                                "window": "5h",
                                "remainingFraction": 0.41,
                                "resetTime": "2026-11-24T00:00:00Z"
                            },
                            {
                                "id": "gemini-weekly",
                                "window": "weekly",
                                "remainingFraction": 0.85,
                                "resetTime": "2026-11-29T00:00:00Z"
                            }
                        ]
                    },
                    {
                        "id": "third-party-models",
                        "displayName": "Claude and GPT models",
                        "buckets": [
                            {
                                "id": "3p-5h",
                                "window": "5h",
                                "remainingFraction": 1.0,
                                "resetTime": "2026-11-24T00:00:00Z"
                            },
                            {
                                "id": "3p-weekly",
                                "window": "weekly",
                                "remainingFraction": 1.0,
                                "resetTime": "2026-11-29T00:00:00Z"
                            }
                        ]
                    }
                ]
            }
        });

        let mut q5 = None;
        let mut qw = None;
        let mut q3_5 = None;
        let mut q3_w = None;
        let mut q_argon = None;

        parse_quota_buckets_from_json(&sample, &mut q5, &mut qw, &mut q3_5, &mut q3_w, &mut q_argon);

        assert!((q5.unwrap().remaining_pct - 41.0).abs() < 0.01);
        assert!((qw.unwrap().remaining_pct - 85.0).abs() < 0.01);
        assert!((q3_5.unwrap().remaining_pct - 100.0).abs() < 0.01);
        assert!((q3_w.unwrap().remaining_pct - 100.0).abs() < 0.01);
    }

    /// Real `daily-cloudcode-pa` `retrieveUserQuotaSummary` response captured 2026-11-24.
    const REAL_SUMMARY: &str = r#"{"groups":[{"buckets":[
        {"bucketId":"gemini-weekly","displayName":"Weekly Limit Remaining","window":"weekly","resetTime":"2026-12-01T04:53:54Z","description":"You have used some of your weekly limit, it will fully refresh in 6 days, 13 hours.","remainingFraction":0.6620478},
        {"bucketId":"gemini-5h","displayName":"Five Hour Limit Remaining","window":"5h","resetTime":"2026-11-24T19:18:25Z","description":"You have used some of your 5-hour limit, it will fully refresh in 3 hours, 43 minutes.","remainingFraction":0.6545236}],
        "displayName":"Gemini Models","description":"Models within this group: Gemini 4 Neon, Gemini 4 Carbon, Gemini 4 Argon, Gemini 4 Hydrogen, Gemini 3.8 Flash"},
        {"buckets":[
        {"bucketId":"3p-weekly","displayName":"Weekly Limit Remaining","window":"weekly","resetTime":"2026-12-01T15:35:14Z","remainingFraction":1},
        {"bucketId":"3p-5h","displayName":"Five Hour Limit Remaining","window":"5h","resetTime":"2026-11-24T20:35:14Z","remainingFraction":1}],
        "displayName":"Claude and GPT models","description":"Models within this group: Claude Opus 5.5, Claude Sonnet 5.5, GPT-OSS 120B"}],
        "description":"Within each group, models share a weekly limit and a 5-hour limit."}"#;

    fn parse_all(val: &Value) -> [Option<QuotaBucket>; 5] {
        let (mut a, mut b, mut c, mut d, mut e) = (None, None, None, None, None);
        parse_quota_buckets_from_json(val, &mut a, &mut b, &mut c, &mut d, &mut e);
        [a, b, c, d, e]
    }

    #[test]
    fn parses_real_antigravity_summary() {
        let val: Value = serde_json::from_str(REAL_SUMMARY).unwrap();
        let [q5, qw, q3_5, q3_w, _] = parse_all(&val);
        let (q5, qw) = (q5.unwrap(), qw.unwrap());
        assert!((q5.remaining_pct - 65.45236).abs() < 0.01);
        assert!((qw.remaining_pct - 66.20478).abs() < 0.01);
        assert_eq!(q5.window_hours, 5);
        assert_eq!(qw.window_hours, 168);
        assert_eq!(q5.reset_at.unwrap().to_rfc3339(), "2026-11-24T19:18:25+00:00");
        assert!((q3_5.unwrap().remaining_pct - 100.0).abs() < 0.01);
        assert!((q3_w.unwrap().remaining_pct - 100.0).abs() < 0.01);
    }

    #[test]
    fn full_bucket_has_no_reset_countdown() {
        let val: Value = serde_json::from_str(REAL_SUMMARY).unwrap();
        let [_, _, q3_5, q3_w, _] = parse_all(&val);
        assert_eq!(q3_5.unwrap().reset_at, None);
        assert_eq!(q3_w.unwrap().reset_at, None);
    }

    #[test]
    fn missing_remaining_fraction_means_exhausted() {
        // Protobuf JSON omits zero-valued fields, so an exhausted bucket has no remainingFraction.
        let val = serde_json::json!({"groups": [{"displayName": "Gemini Models", "buckets": [
            {"bucketId": "gemini-5h", "window": "5h", "resetTime": "2026-11-24T19:18:25Z"}
        ]}]});
        let [q5, ..] = parse_all(&val);
        let q5 = q5.unwrap();
        assert_eq!(q5.remaining_pct, 0.0);
        assert!(q5.reset_at.is_some());
    }

    #[test]
    fn google_error_message_includes_status_reason_and_message() {
        let body = r#"{"error":{"code":403,"message":"You do not have a valid license of this product.","status":"PERMISSION_DENIED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"SUBSCRIPTION_REQUIRED"}]}}"#;
        assert_eq!(
            google_error_message(403, body),
            "HTTP 403 SUBSCRIPTION_REQUIRED: You do not have a valid license of this product."
        );
    }

    #[test]
    fn google_error_message_falls_back_to_raw_body() {
        assert_eq!(google_error_message(502, "Bad Gateway"), "HTTP 502: Bad Gateway");
    }

    #[test]
    fn unsupported_client_is_detected_from_load_code_assist() {
        let load = serde_json::json!({
            "allowedTiers": [{"id": "standard-tier", "isDefault": true}],
            "ineligibleTiers": [{
                "reasonCode": "UNSUPPORTED_CLIENT",
                "reasonMessage": "This client is no longer supported for Gemini Code Assist for individuals."
            }]
        });
        assert_eq!(
            unsupported_client_reason(&load).as_deref(),
            Some(stale_client_msg().as_str())
        );
        assert_eq!(unsupported_client_reason(&serde_json::json!({"allowedTiers": []})), None);
    }

    fn empty_result() -> QuotaFetchResult {
        QuotaFetchResult {
            updated_tokens: OAuthTokens {
                access_token: "a".into(),
                refresh_token: None,
                expires_at: None,
                project_id: None,
                issued_client_id: None,
            },
            tier: None,
            quota_5h: None,
            quota_weekly: None,
            quota_3p_5h: None,
            quota_3p_weekly: None,
            quota_argon_weekly: None,
        }
    }

    #[test]
    fn result_without_any_bucket_is_an_error_with_the_last_api_error() {
        let err = require_quota_data(empty_result(), Some("HTTP 403 SUBSCRIPTION_REQUIRED: x".into()), "current")
            .unwrap_err();
        assert_eq!(err, "HTTP 403 SUBSCRIPTION_REQUIRED: x");

        let err = require_quota_data(empty_result(), None, "current").unwrap_err();
        assert_eq!(err, no_quota_data_msg());
    }

    #[test]
    fn no_data_with_a_gemini_cli_token_asks_to_relink() {
        let mut res = empty_result();
        res.updated_tokens.issued_client_id = Some("legacy-client".to_string());
        let err = require_quota_data(res, Some("HTTP 403: The caller does not have permission".into()), "current")
            .unwrap_err();
        assert_eq!(err, stale_client_msg());
    }

    #[test]
    fn no_data_with_a_current_client_token_keeps_the_api_error() {
        let mut res = empty_result();
        res.updated_tokens.issued_client_id = Some("current".to_string());
        let err = require_quota_data(res, Some("HTTP 403: x".into()), "current").unwrap_err();
        assert_eq!(err, "HTTP 403: x");
    }

    #[test]
    fn result_with_a_bucket_is_ok() {
        let mut res = empty_result();
        res.quota_3p_5h = Some(QuotaBucket::new_5h(40.0, None));
        let ok = require_quota_data(res, Some("ignored".into()), "current").unwrap();
        assert!((ok.quota_3p_5h.unwrap().remaining_pct - 40.0).abs() < 0.01);
    }

    #[test]
    fn test_extract_query_param() {
        let line = "GET /oauth2callback?code=4%2F0AeanS0xyz&scope=email HTTP/1.1";
        assert_eq!(
            extract_query_param(line, "code").as_deref(),
            Some("4/0AeanS0xyz")
        );
    }
}
