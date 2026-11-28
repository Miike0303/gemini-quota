//! Starts the quota windows of idle accounts by sending one short prompt per
//! account through the official Antigravity CLI (`agy`).
//!
//! Google starts an account's 5 h and weekly windows at its first request, so
//! an account that sits at 100% after a reset only starts counting when it is
//! next used. `agy` signs in with the Windows credential `gemini:antigravity`,
//! which the Antigravity IDE shares: the session is swapped to each account in
//! turn and restored afterwards, so this only runs while neither the IDE nor
//! `agy` is running. A backup file lets the next app start restore the session
//! if the app dies mid-way, or if the IDE opened during a run and may write a
//! swapped session back.

use crate::i18n::{t, tf};
use crate::models::{Account, AuthMode, OAuthTokens, FULL_QUOTA_PCT};
use crate::oauth_api::{fetch_account_quota, fresh_tokens, QuotaFetchResult};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::fs;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const AGY_CREDENTIAL_TARGET: &str = "gemini:antigravity";
/// Cheapest Gemini model in `agy models` that stays in Antigravity after
/// 2026-11-30, when Gemini 3.8 Flash leaves.
pub const START_MODEL: &str = "gemini-4-hydrogen-low";
pub const START_MODEL_LABEL: &str = "Gemini 4 Hydrogen (Low)";
const START_PROMPT: &str = "hola";
/// Processes that use the shared session: the IDE, its language server and the CLI.
const BLOCKING_PROCESSES: [&str; 4] = ["Antigravity.exe", "Antigravity IDE.exe", "language_server.exe", "agy.exe"];
const AGY_TIMEOUT: Duration = Duration::from_secs(150);
/// Access tokens handed to `agy` stay valid well past `AGY_TIMEOUT`, so `agy`
/// never refreshes and rewrites the shared credential during a run.
const MIN_TOKEN_VALIDITY_MINS: i64 = 10;
fn unknown_session() -> String {
    t("starter.unknown_session")
}
fn no_session() -> String {
    t("starter.no_session")
}
fn not_sent() -> String {
    t("starter.not_sent")
}
fn opened_during_run() -> String {
    t("starter.opened_during_run")
}

/// OAuth accounts whose Gemini weekly quota is full with no window started and
/// whose tokens `agy` can use.
pub fn accounts_to_start<'a>(accounts: &'a [Account], antigravity_id: &str) -> Vec<&'a Account> {
    accounts
        .iter()
        .filter(|a| {
            a.auth_mode == AuthMode::OAuth
                && a.oauth_tokens.as_ref().is_some_and(|t| agy_can_use(t, antigravity_id))
                && a.last_sync.is_some()
                && a.last_error.is_none()
                && a.quota_weekly.reset_at.is_none()
                && a.quota_weekly.remaining_pct >= FULL_QUOTA_PCT
        })
        .collect()
}

/// `agy` refreshes with the Antigravity OAuth client, so it cannot use tokens
/// issued to any other client or tokens without a refresh token.
fn agy_can_use(tokens: &OAuthTokens, antigravity_id: &str) -> bool {
    tokens.refresh_token.as_deref().is_some_and(|r| !r.is_empty())
        && tokens.issued_client_id.as_deref().is_none_or(|id| id == antigravity_id)
}

const IDE_PROCESS: &str = "Antigravity.exe";

/// `agy-node.cmd` runs Antigravity.exe as Node with an `--import=` loader for
/// agent sidecars. Those outlive the IDE and never touch the session; the IDE
/// and its Electron helpers never pass `--import=`.
fn is_node_sidecar(command_line: &str) -> bool {
    command_line.contains("--import=")
}

/// The processes in `running` (name, command line when readable) that block a
/// session swap, deduplicated by name. An Antigravity.exe whose command line
/// cannot be read counts as the IDE.
pub fn blocking_processes<'a>(running: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Vec<String> {
    let mut found: Vec<String> = running
        .into_iter()
        .filter(|(name, command_line)| !(name.eq_ignore_ascii_case(IDE_PROCESS) && command_line.is_some_and(is_node_sidecar)))
        .filter_map(|(name, _)| BLOCKING_PROCESSES.iter().find(|b| b.eq_ignore_ascii_case(name)))
        .map(|b| b.to_string())
        .collect();
    found.sort();
    found.dedup();
    found
}

/// The `agy` session for `email`: the current session with its token and email
/// replaced, every other field (sign-in method, writer id) kept as is.
pub fn session_for(current: &Value, tokens: &OAuthTokens, email: &str, now: DateTime<Utc>) -> Result<String, String> {
    let mut session = current.clone();
    let fields = session
        .as_object_mut()
        .filter(|o| o.contains_key("token") && o.contains_key("id_token_email"))
        .ok_or_else(unknown_session)?;
    let expiry = tokens.expires_at.unwrap_or(now);
    fields.insert(
        "token".into(),
        json!({
            "access_token": tokens.access_token,
            "token_type": "Bearer",
            "refresh_token": tokens.refresh_token,
            "expiry": expiry.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            "expires_in": (expiry - now).num_seconds().max(0),
        }),
    );
    fields.insert("id_token_email".into(), json!(email));
    serde_json::to_string(&session).map_err(|e| e.to_string())
}

/// Stable 64-bit FNV-1a of a refresh token, so the backup can recognize a
/// swapped session without storing the swapped tokens.
fn fingerprint(refresh_token: &str) -> String {
    let hash = refresh_token
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    format!("{hash:016x}")
}

/// The refresh token stored in a session blob.
fn refresh_token_in_blob(blob: &str) -> Option<String> {
    let session: Value = serde_json::from_str(blob).ok()?;
    session["token"]["refresh_token"].as_str().filter(|r| !r.is_empty()).map(String::from)
}

/// The refresh token of the Antigravity IDE's own session.
pub fn ide_refresh_token() -> Result<String, String> {
    let cred = wincred::read(AGY_CREDENTIAL_TARGET)?.ok_or_else(|| t("starter.no_ide_session"))?;
    refresh_token_in_blob(&cred.blob).ok_or_else(|| t("starter.no_ide_token"))
}

fn session_fingerprint(blob: &str) -> Option<String> {
    let session: Value = serde_json::from_str(blob).ok()?;
    session["token"]["refresh_token"].as_str().filter(|r| !r.is_empty()).map(fingerprint)
}

/// A credential as Windows stores it, enough to write it back unchanged.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredCredential {
    pub blob: String,
    pub user_name: Option<String>,
    pub comment: Option<String>,
    pub persist: u32,
}

impl fmt::Debug for StoredCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCredential")
            .field("blob", &format_args!("<{} bytes>", self.blob.len()))
            .field("user_name", &self.user_name)
            .field("comment", &self.comment)
            .field("persist", &self.persist)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionBackup {
    original: StoredCredential,
    /// Fingerprints of the refresh tokens swapped in.
    swapped: Vec<String>,
}

/// What the shared credential holds when a backup is found.
#[derive(Debug, Clone, PartialEq)]
enum CurrentSession {
    Missing,
    /// Fingerprint of its refresh token, when it has one.
    Present(Option<String>),
}

/// Whether a backup must be restored: only when the credential is gone or still
/// holds a refresh token this app swapped in. A new sign-in brings a new refresh
/// token, so a session the user chose after a crash is left alone.
fn should_restore(backup: &SessionBackup, current: &CurrentSession) -> bool {
    match current {
        CurrentSession::Missing => true,
        CurrentSession::Present(Some(fp)) => backup.swapped.contains(fp),
        CurrentSession::Present(None) => false,
    }
}

/// Everything a run touches outside this process, so the swap can be tested.
pub trait System {
    fn read_session(&self) -> Result<Option<StoredCredential>, String>;
    fn write_session(&self, cred: &StoredCredential) -> Result<(), String>;
    fn blockers(&self) -> Result<Vec<String>, String>;
    fn fresh_tokens(&self, tokens: &OAuthTokens) -> Result<OAuthTokens, String>;
    fn send_prompt(&self) -> Result<(), String>;
    fn read_quota(&self, tokens: &OAuthTokens) -> Result<QuotaFetchResult, String>;
}

pub struct WindowsSystem {
    pub client_id: String,
    pub client_secret: String,
}

impl System for WindowsSystem {
    fn read_session(&self) -> Result<Option<StoredCredential>, String> {
        wincred::read(AGY_CREDENTIAL_TARGET)
    }
    fn write_session(&self, cred: &StoredCredential) -> Result<(), String> {
        wincred::write(AGY_CREDENTIAL_TARGET, cred)
    }
    fn blockers(&self) -> Result<Vec<String>, String> {
        blocking_now()
    }
    fn fresh_tokens(&self, tokens: &OAuthTokens) -> Result<OAuthTokens, String> {
        fresh_tokens(tokens, &self.client_id, &self.client_secret, chrono::Duration::minutes(MIN_TOKEN_VALIDITY_MINS))
    }
    fn send_prompt(&self) -> Result<(), String> {
        run_agy()
    }
    fn read_quota(&self, tokens: &OAuthTokens) -> Result<QuotaFetchResult, String> {
        fetch_account_quota(tokens, &self.client_id, &self.client_secret)
    }
}

pub struct StartTarget {
    pub account_id: String,
    pub alias: String,
    pub email: String,
    pub tokens: OAuthTokens,
}

pub struct StartOutcome {
    pub account_id: String,
    pub alias: String,
    /// The quota read right after the prompt, when its weekly window started.
    pub result: Result<QuotaFetchResult, String>,
}

pub struct StartReport {
    pub outcomes: Vec<StartOutcome>,
    /// Something the user must act on, such as restarting Antigravity.
    pub warning: Option<String>,
}

pub fn targets(accounts: &[Account], antigravity_id: &str) -> Vec<StartTarget> {
    accounts_to_start(accounts, antigravity_id)
        .into_iter()
        .filter_map(|a| {
            Some(StartTarget {
                account_id: a.id.clone(),
                alias: a.alias.clone(),
                email: a.email.clone(),
                tokens: a.oauth_tokens.clone()?,
            })
        })
        .collect()
}

pub fn backup_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("GeminiQuota")
        .join("agy_session_backup.json")
}

fn write_backup(path: &Path, backup: &SessionBackup) -> Result<(), String> {
    let json = serde_json::to_vec(backup).map_err(|e| e.to_string())?;
    let mut file = fs::File::create(path).map_err(|e| tf("starter.backup_failed", &[("err", &e.to_string())]))?;
    file.write_all(&json)
        .and_then(|()| file.sync_all())
        .map_err(|e| tf("starter.backup_failed", &[("err", &e.to_string())]))
}

/// Restores the session left swapped by an interrupted run. `Some` describes
/// what happened, for the status bar: `Err` when the restore failed. The
/// backup is kept whenever the credential cannot be read or written, so the
/// next start tries again.
pub fn recover_interrupted_run(sys: &impl System, path: &Path) -> Option<Result<String, String>> {
    let backup: SessionBackup = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    let current = match sys.read_session() {
        Ok(None) => CurrentSession::Missing,
        Ok(Some(cred)) => CurrentSession::Present(session_fingerprint(&cred.blob)),
        Err(_) => return None,
    };
    if !should_restore(&backup, &current) {
        let _ = fs::remove_file(path);
        return None;
    }
    if let Err(err) = sys.write_session(&backup.original) {
        return Some(Err(tf("starter.restore_failed", &[("err", &err)])));
    }
    let _ = fs::remove_file(path);
    let opened = !sys.blockers().is_ok_and(|b| b.is_empty());
    Some(Ok(if opened {
        t("starter.restored_reopen")
    } else {
        t("starter.restored")
    }))
}

/// Running processes that block a swap right now.
pub fn blocking_now() -> Result<Vec<String>, String> {
    let running = processes::running()?;
    let with_lines: Vec<(String, Option<String>)> = running
        .into_iter()
        .map(|(pid, name)| {
            let line = name.eq_ignore_ascii_case(IDE_PROCESS).then(|| processes::command_line(pid)).flatten();
            (name, line)
        })
        .collect();
    Ok(blocking_processes(with_lines.iter().map(|(n, l)| (n.as_str(), l.as_deref()))))
}

fn agy_path() -> PathBuf {
    let winget = dirs::data_local_dir().map(|d| d.join("Microsoft").join("WinGet").join("Links").join("agy.exe"));
    winget.filter(|p| p.exists()).unwrap_or_else(|| PathBuf::from("agy.exe"))
}

/// Sends the start prompt with whatever account the shared session holds.
fn run_agy() -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = std::env::temp_dir().join("gemini-quota-agy");
    fs::create_dir_all(&dir).map_err(|e| tf("starter.tempdir_failed", &[("err", &e.to_string())]))?;
    let out_path = dir.join("agy-output.txt");
    let out = fs::File::create(&out_path).map_err(|e| e.to_string())?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut child = Command::new(agy_path())
        .args(["-p", START_PROMPT, "--model", START_MODEL, "--disable-slash-commands", "--print-timeout", "120s"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| tf("starter.agy_run_failed", &[("err", &e.to_string())]))?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if started.elapsed() > AGY_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(200));
    };
    let output = fs::read_to_string(&out_path).unwrap_or_default();
    let _ = fs::remove_file(&out_path);
    match status {
        Some(status) if status.success() => Ok(()),
        Some(status) => {
            let last = output
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map_or_else(|| t("starter.no_output"), |l| l.chars().take(200).collect::<String>());
            Err(tf("starter.agy_failed", &[("status", &status.to_string()), ("last", &last)]))
        }
        None => Err(t("starter.agy_timeout")),
    }
}

/// Restores the original session when dropped, so an error or a panic in the
/// middle of a run never leaves the IDE signed in with another account.
struct RestoreGuard<'a, S: System> {
    sys: &'a S,
    original: StoredCredential,
    backup: PathBuf,
    restored: bool,
}

impl<S: System> RestoreGuard<'_, S> {
    /// Writes the original session back. The backup is removed only after a
    /// successful write, and kept when `keep_backup` asks for a later check.
    fn restore(&mut self, keep_backup: bool) -> Result<(), String> {
        self.sys.write_session(&self.original)?;
        self.restored = true;
        if !keep_backup {
            let _ = fs::remove_file(&self.backup);
        }
        Ok(())
    }
}

impl<S: System> Drop for RestoreGuard<'_, S> {
    fn drop(&mut self) {
        if !self.restored {
            let _ = self.restore(false);
        }
    }
}

/// Sends the start prompt from every target account, then restores the
/// original session. `Err` means nothing was sent; per-account failures are in
/// the outcomes. The run stops at the first sign that the IDE or `agy` opened,
/// since either may have loaded a swapped session.
pub fn start_windows(
    sys: &impl System,
    targets: &[StartTarget],
    backup_file: &Path,
    progress: impl Fn(String),
) -> Result<StartReport, String> {
    let blocking = sys.blockers()?;
    if !blocking.is_empty() {
        return Err(tf("starter.close_first", &[("names", &blocking.join(", "))]));
    }
    let original = sys.read_session()?.ok_or_else(no_session)?;
    let session: Value = serde_json::from_str(&original.blob).map_err(|_| unknown_session())?;
    if session.get("token").is_none() || session.get("id_token_email").is_none() {
        return Err(unknown_session());
    }
    let backup = SessionBackup {
        original: original.clone(),
        swapped: targets
            .iter()
            .filter_map(|t| t.tokens.refresh_token.as_deref().map(fingerprint))
            .collect(),
    };
    write_backup(backup_file, &backup)?;
    let mut guard = RestoreGuard { sys, original: original.clone(), backup: backup_file.to_path_buf(), restored: false };

    let mut outcomes = Vec::new();
    let mut opened = false;
    for (i, target) in targets.iter().enumerate() {
        let result = if opened {
            Err(not_sent())
        } else {
            progress(tf(
                "starter.progress",
                &[("alias", &target.alias), ("i", &(i + 1).to_string()), ("total", &targets.len().to_string())],
            ));
            let result = start_one(sys, target, &session, &original);
            opened = !sys.blockers().is_ok_and(|b| b.is_empty());
            result
        };
        outcomes.push(StartOutcome { account_id: target.account_id.clone(), alias: target.alias.clone(), result });
    }

    let warning = match guard.restore(opened) {
        Ok(()) if opened => Some(opened_during_run()),
        Ok(()) => None,
        Err(err) => Some(tf("starter.restore_retry", &[("err", &err)])),
    };
    if warning.is_some() {
        // Keep the backup for the next start: the guard must not remove it.
        guard.restored = true;
    }
    Ok(StartReport { outcomes, warning })
}

fn start_one(
    sys: &impl System,
    target: &StartTarget,
    session: &Value,
    original: &StoredCredential,
) -> Result<QuotaFetchResult, String> {
    let tokens = sys.fresh_tokens(&target.tokens)?;
    let blob = session_for(session, &tokens, &target.email, Utc::now())?;
    sys.write_session(&StoredCredential { blob, ..original.clone() })?;
    sys.send_prompt()?;
    let quota = sys.read_quota(&tokens)?;
    match &quota.quota_weekly {
        Some(weekly) if weekly.reset_at.is_some() => Ok(quota),
        _ => Err(t("starter.window_not_started")),
    }
}

/// Windows Credential Manager access for one generic credential.
mod wincred {
    use super::{unknown_session, StoredCredential};
    use crate::i18n::tf;
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND, FILETIME};
    use windows_sys::Win32::Security::Credentials::{
        CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn from_wide(p: *const u16) -> Option<String> {
        if p.is_null() {
            return None;
        }
        // SAFETY: Windows returns NUL-terminated strings in CREDENTIALW.
        let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
        Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) }))
    }

    pub fn read(target: &str) -> Result<Option<StoredCredential>, String> {
        let target = wide(target);
        let mut ptr: *mut CREDENTIALW = null_mut();
        // SAFETY: valid NUL-terminated target and out pointer; freed with CredFree.
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) } == 0 {
            let code = unsafe { GetLastError() };
            return if code == ERROR_NOT_FOUND { Ok(None) } else { Err(tf("starter.credread_failed", &[("code", &code.to_string())])) };
        }
        // SAFETY: CredReadW succeeded, so `ptr` points to a valid CREDENTIALW.
        let cred = unsafe { &*ptr };
        let blob: &[u8] = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            &[]
        } else {
            // SAFETY: non-null blob of CredentialBlobSize bytes owned by `ptr`.
            unsafe { std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize) }
        };
        let result = if cred.AttributeCount > 0 {
            Err(unknown_session())
        } else {
            // go-keyring stores UTF-8; anything else could not be written back exactly.
            String::from_utf8(blob.to_vec())
                .map(|blob| {
                    Some(StoredCredential {
                        blob,
                        user_name: from_wide(cred.UserName),
                        comment: from_wide(cred.Comment),
                        persist: cred.Persist,
                    })
                })
                .map_err(|_| unknown_session())
        };
        unsafe { CredFree(ptr as *const c_void) };
        result
    }

    pub fn write(target: &str, cred: &StoredCredential) -> Result<(), String> {
        let mut target = wide(target);
        let mut user = cred.user_name.as_deref().map(wide);
        let mut comment = cred.comment.as_deref().map(wide);
        let mut blob = cred.blob.clone().into_bytes();
        let credential = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            Comment: comment.as_mut().map_or(null_mut(), |c| c.as_mut_ptr()),
            LastWritten: FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: if blob.is_empty() { null_mut() } else { blob.as_mut_ptr() },
            Persist: cred.persist,
            AttributeCount: 0,
            Attributes: null_mut(),
            TargetAlias: null_mut(),
            UserName: user.as_mut().map_or(null_mut(), |u| u.as_mut_ptr()),
        };
        // SAFETY: every pointer in `credential` outlives the call.
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(tf("starter.credwrite_failed", &[("code", &unsafe { GetLastError() }.to_string())]));
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn delete(target: &str) {
        use windows_sys::Win32::Security::Credentials::CredDeleteW;
        let target = wide(target);
        // SAFETY: valid NUL-terminated target.
        unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    }
}

/// Running processes from a Toolhelp snapshot, and their command lines.
mod processes {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, UNICODE_STRING};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    /// Command lines longer than this are not read.
    const MAX_COMMAND_LINE_BYTES: u32 = 64 * 1024;

    /// (process id, executable name) of every running process.
    pub fn running() -> Result<Vec<(u32, String)>, String> {
        // SAFETY: the snapshot handle is closed below; the entry size is set as required.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(crate::i18n::t("starter.list_processes_failed"));
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snapshot, &mut entry) == 0 {
                CloseHandle(snapshot);
                return Err(crate::i18n::t("starter.list_processes_failed"));
            }
            let mut names = Vec::new();
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                names.push((entry.th32ProcessID, String::from_utf16_lossy(&entry.szExeFile[..len])));
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
            CloseHandle(snapshot);
            Ok(names)
        }
    }

    /// The command line of process `pid`, or `None` when it cannot be read.
    pub fn command_line(pid: u32) -> Option<String> {
        // SAFETY: the handle is closed on every path; the buffer is u64-aligned
        // and as long as the size Windows reports, and holds a UNICODE_STRING
        // whose Buffer points inside it.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut needed = 0u32;
            NtQueryInformationProcess(handle, ProcessCommandLineInformation, std::ptr::null_mut(), 0, &mut needed);
            if needed < size_of::<UNICODE_STRING>() as u32 || needed > MAX_COMMAND_LINE_BYTES {
                CloseHandle(handle);
                return None;
            }
            let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
            let status = NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            );
            CloseHandle(handle);
            if status < 0 {
                return None;
            }
            let text = &*(buf.as_ptr() as *const UNICODE_STRING);
            if text.Buffer.is_null() || text.Length == 0 {
                return Some(String::new());
            }
            let units = std::slice::from_raw_parts(text.Buffer, usize::from(text.Length) / 2);
            Some(String::from_utf16_lossy(units))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::QuotaBucket;
    use chrono::{Duration as ChronoDuration, TimeZone};
    use std::cell::RefCell;

    fn oauth_account(alias: &str, weekly: QuotaBucket) -> Account {
        let mut acc = Account::new_manual(alias.into(), format!("{alias}@x.com"), "AI Pro".into(), 100.0, None, 100.0, None);
        acc.id = alias.into();
        acc.auth_mode = AuthMode::OAuth;
        acc.oauth_tokens = Some(tokens("1//refresh"));
        acc.quota_weekly = weekly;
        acc
    }

    fn tokens(refresh: &str) -> OAuthTokens {
        OAuthTokens {
            access_token: "ya29.new".into(),
            refresh_token: Some(refresh.into()),
            expires_at: Some(Utc.with_ymd_and_hms(2026, 11, 26, 18, 0, 0).unwrap()),
            project_id: None,
            issued_client_id: None,
        }
    }

    fn weekly(pct: f32, reset: bool) -> QuotaBucket {
        QuotaBucket { remaining_pct: pct, reset_at: reset.then(|| Utc::now() + ChronoDuration::days(3)), window_hours: 168 }
    }

    #[test]
    fn refresh_token_is_read_from_the_session_blob() {
        let blob = json!({"token": {"access_token": "a", "refresh_token": "r1"}}).to_string();
        assert_eq!(refresh_token_in_blob(&blob), Some("r1".to_string()));
        assert_eq!(refresh_token_in_blob(&json!({"token": {"refresh_token": ""}}).to_string()), None);
        assert_eq!(refresh_token_in_blob("not json"), None);
    }

    #[test]
    fn token_issued_to_the_current_client_is_usable() {
        let mut ok = oauth_account("same", weekly(100.0, false));
        ok.oauth_tokens.as_mut().unwrap().issued_client_id = Some("current-client".into());
        assert_eq!(accounts_to_start(&[ok], "current-client").len(), 1);
    }

    #[test]
    fn only_full_idle_oauth_accounts_need_a_start() {
        let mut manual = oauth_account("manual", weekly(100.0, false));
        manual.auth_mode = AuthMode::Manual;
        let mut failed = oauth_account("failed", weekly(100.0, false));
        failed.last_error = Some("403".into());
        let mut never_synced = oauth_account("never", weekly(100.0, false));
        never_synced.last_sync = None;
        let mut gemini_cli = oauth_account("gemini-cli", weekly(100.0, false));
        gemini_cli.oauth_tokens.as_mut().unwrap().issued_client_id = Some("legacy-client".into());
        let mut no_refresh = oauth_account("no-refresh", weekly(100.0, false));
        no_refresh.oauth_tokens.as_mut().unwrap().refresh_token = None;
        let accounts = [
            oauth_account("idle", weekly(100.0, false)),
            oauth_account("started", weekly(100.0, true)),
            oauth_account("used", weekly(71.0, true)),
            manual,
            failed,
            never_synced,
            gemini_cli,
            no_refresh,
        ];
        let ids: Vec<&str> = accounts_to_start(&accounts, "current-client").iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["idle"]);
    }

    #[test]
    fn ide_and_cli_processes_block_a_swap() {
        let ide = r#""C:\Programs\Antigravity\Antigravity.exe" "#;
        let helper = r#""C:\Programs\Antigravity\Antigravity.exe" --type=renderer --user-data-dir=x"#;
        let running = [
            ("explorer.exe", None),
            ("antigravity.exe", Some(helper)),
            ("Antigravity.exe", Some(ide)),
            ("AGY.EXE", None),
            ("language_server.exe", None),
            ("Code.exe", None),
        ];
        assert_eq!(blocking_processes(running), ["Antigravity.exe", "agy.exe", "language_server.exe"]);
        assert!(blocking_processes([("explorer.exe", None), ("gemini-quota.exe", None)]).is_empty());
    }

    #[test]
    fn a_node_sidecar_run_by_agy_node_does_not_block() {
        // `agy-node.cmd` runs Antigravity.exe as Node for agent sidecars; it
        // outlives the IDE and never touches the session.
        let sidecar = r#""C:\Programs\Antigravity\Antigravity.exe" --import=file:///C:/Users/u/.gemini/antigravity/lib/node_modules/sidecar_sdk/register_loader.js main.mjs"#;
        assert!(blocking_processes([("Antigravity.exe", Some(sidecar))]).is_empty());
        // Unreadable command line: assume it is the IDE.
        assert_eq!(blocking_processes([("Antigravity.exe", None)]), ["Antigravity.exe"]);
        // Only Antigravity.exe gets the exception.
        assert_eq!(blocking_processes([("agy.exe", Some(sidecar))]), ["agy.exe"]);
    }

    #[test]
    fn reads_the_command_line_of_a_running_process() {
        let own = processes::command_line(std::process::id()).expect("own command line");
        assert!(own.contains("gemini_quota") || own.contains("gemini-quota"), "{own}");
    }

    #[test]
    fn session_keeps_its_fields_and_swaps_token_and_email() {
        let current = json!({
            "token": {"access_token": "ya29.old", "token_type": "Bearer", "refresh_token": "1//old",
                      "expiry": "2026-11-26T11:24:52.2757153-06:00", "expires_in": 3599},
            "auth_method": "consumer",
            "id_token_email": "ide@x.com",
            "writer_id": "writer-123"
        });
        let now = Utc.with_ymd_and_hms(2026, 11, 26, 17, 0, 0).unwrap();
        let blob = session_for(&current, &tokens("1//refresh"), "other@x.com", now).unwrap();
        let session: Value = serde_json::from_str(&blob).unwrap();
        assert_eq!(
            session,
            json!({
                "token": {"access_token": "ya29.new", "token_type": "Bearer", "refresh_token": "1//refresh",
                          "expiry": "2026-11-26T18:00:00Z", "expires_in": 3600},
                "auth_method": "consumer",
                "id_token_email": "other@x.com",
                "writer_id": "writer-123"
            })
        );
        let unknown = session_for(&json!({"unexpected": 1}), &tokens("1//r"), "a@x.com", now);
        assert_eq!(unknown, Err(unknown_session()));
    }

    #[test]
    fn backup_is_restored_only_while_a_swapped_session_remains() {
        let backup = SessionBackup {
            original: credential("ide@x.com", "1//ide"),
            swapped: vec![fingerprint("1//a"), fingerprint("1//b")],
        };
        assert!(should_restore(&backup, &CurrentSession::Present(Some(fingerprint("1//b")))));
        assert!(should_restore(&backup, &CurrentSession::Missing));
        assert!(!should_restore(&backup, &CurrentSession::Present(Some(fingerprint("1//ide")))));
        // A new sign-in, even to a swapped account, brings a new refresh token.
        assert!(!should_restore(&backup, &CurrentSession::Present(Some(fingerprint("1//a-new-login")))));
        assert!(!should_restore(&backup, &CurrentSession::Present(None)));
    }

    #[test]
    fn credential_round_trip_keeps_blob_and_fields() {
        let target = "gemini-quota-test:round-trip";
        let cred = StoredCredential {
            blob: r#"{"id_token_email":"a@x.com","ñ":"✓"}"#.into(),
            user_name: Some("antigravity".into()),
            comment: None,
            persist: 2,
        };
        wincred::write(target, &cred).unwrap();
        let read = wincred::read(target);
        wincred::delete(target);
        assert_eq!(read, Ok(Some(cred)));
        assert_eq!(wincred::read(target), Ok(None));
    }

    #[test]
    fn empty_credential_reads_as_an_empty_blob() {
        let target = "gemini-quota-test:empty";
        let cred = StoredCredential { blob: String::new(), user_name: None, comment: None, persist: 2 };
        wincred::write(target, &cred).unwrap();
        let read = wincred::read(target);
        wincred::delete(target);
        assert_eq!(read, Ok(Some(cred)));
    }

    #[test]
    fn debug_output_hides_the_session() {
        let shown = format!("{:?}", credential("a@x.com", "1//secret"));
        assert!(!shown.contains("1//secret") && !shown.contains("a@x.com"), "{shown}");
    }

    // ---- Swap runs against a fake system ----

    fn credential(email: &str, refresh: &str) -> StoredCredential {
        let blob = json!({
            "token": {"access_token": "ya29.x", "token_type": "Bearer", "refresh_token": refresh,
                      "expiry": "2026-11-26T18:00:00Z", "expires_in": 3600},
            "auth_method": "consumer", "id_token_email": email, "writer_id": "w"
        });
        StoredCredential { blob: blob.to_string(), user_name: Some("antigravity".into()), comment: None, persist: 2 }
    }

    fn quota_started() -> QuotaFetchResult {
        QuotaFetchResult {
            updated_tokens: tokens("1//x"),
            tier: None,
            quota_5h: None,
            quota_weekly: Some(weekly(99.0, true)),
            quota_3p_5h: None,
            quota_3p_weekly: None,
            quota_argon_weekly: None,
        }
    }

    #[derive(Default)]
    struct FakeSystem {
        session: RefCell<Option<StoredCredential>>,
        /// Emails of the sessions active at each prompt.
        prompts: RefCell<Vec<String>>,
        /// The IDE opens once this many prompts were sent.
        ide_opens_after: Option<usize>,
        /// Prompt number (1-based) that fails, and one that panics.
        failing_prompt: Option<usize>,
        panicking_prompt: Option<usize>,
        read_fails: bool,
    }

    impl System for FakeSystem {
        fn read_session(&self) -> Result<Option<StoredCredential>, String> {
            if self.read_fails {
                return Err("CredRead falló (5)".into());
            }
            Ok(self.session.borrow().clone())
        }
        fn write_session(&self, cred: &StoredCredential) -> Result<(), String> {
            *self.session.borrow_mut() = Some(cred.clone());
            Ok(())
        }
        fn blockers(&self) -> Result<Vec<String>, String> {
            let opened = self.ide_opens_after.is_some_and(|n| self.prompts.borrow().len() >= n);
            Ok(if opened { vec!["Antigravity.exe".into()] } else { Vec::new() })
        }
        fn fresh_tokens(&self, tokens: &OAuthTokens) -> Result<OAuthTokens, String> {
            Ok(tokens.clone())
        }
        fn send_prompt(&self) -> Result<(), String> {
            let session: Value = serde_json::from_str(&self.session.borrow().as_ref().unwrap().blob).unwrap();
            self.prompts.borrow_mut().push(session["id_token_email"].as_str().unwrap().to_string());
            let n = self.prompts.borrow().len();
            if self.panicking_prompt == Some(n) {
                panic!("agy crashed");
            }
            if self.failing_prompt == Some(n) {
                return Err("agy falló (exit code: 1): error".into());
            }
            Ok(())
        }
        fn read_quota(&self, _tokens: &OAuthTokens) -> Result<QuotaFetchResult, String> {
            Ok(quota_started())
        }
    }

    fn start_targets() -> Vec<StartTarget> {
        ["a", "b", "c"]
            .iter()
            .map(|n| StartTarget {
                account_id: n.to_string(),
                alias: n.to_uppercase(),
                email: format!("{n}@x.com"),
                tokens: tokens(&format!("1//{n}")),
            })
            .collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("gemini-quota-tests");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);
        path
    }

    fn outcomes(report: &StartReport) -> Vec<(&str, Result<(), &str>)> {
        report
            .outcomes
            .iter()
            .map(|o| (o.account_id.as_str(), o.result.as_ref().map(|_| ()).map_err(String::as_str)))
            .collect()
    }

    #[test]
    fn every_account_gets_its_own_session_and_the_original_comes_back() {
        let original = credential("ide@x.com", "1//ide");
        let sys = FakeSystem { session: RefCell::new(Some(original.clone())), failing_prompt: Some(2), ..Default::default() };
        let backup = scratch("each-account");
        let report = start_windows(&sys, &start_targets(), &backup, |_| {}).unwrap();

        assert_eq!(*sys.prompts.borrow(), ["a@x.com", "b@x.com", "c@x.com"]);
        assert_eq!(outcomes(&report), [("a", Ok(())), ("b", Err("agy falló (exit code: 1): error")), ("c", Ok(()))]);
        assert_eq!(report.warning, None);
        assert_eq!(*sys.session.borrow(), Some(original));
        assert!(!backup.exists());
    }

    #[test]
    fn ide_opening_mid_run_stops_restores_and_keeps_the_backup() {
        let original = credential("ide@x.com", "1//ide");
        let sys = FakeSystem { session: RefCell::new(Some(original.clone())), ide_opens_after: Some(1), ..Default::default() };
        let backup = scratch("ide-opens");
        let report = start_windows(&sys, &start_targets(), &backup, |_| {}).unwrap();

        assert_eq!(*sys.prompts.borrow(), ["a@x.com"]);
        let not_sent = not_sent();
        assert_eq!(outcomes(&report), [("a", Ok(())), ("b", Err(not_sent.as_str())), ("c", Err(not_sent.as_str()))]);
        assert_eq!(report.warning, Some(opened_during_run()));
        assert_eq!(*sys.session.borrow(), Some(original.clone()));
        assert!(backup.exists(), "kept so the next start can undo a swapped session the IDE writes back");

        // The IDE writes account a's session back; the next start restores the original.
        let next_start = FakeSystem { session: RefCell::new(Some(credential("a@x.com", "1//a"))), ..Default::default() };
        let recovered = recover_interrupted_run(&next_start, &backup);
        assert!(matches!(recovered, Some(Ok(_))));
        assert_eq!(*next_start.session.borrow(), Some(original));
        assert!(!backup.exists());
    }

    #[test]
    fn a_panic_mid_run_still_restores_the_original() {
        let original = credential("ide@x.com", "1//ide");
        let sys = FakeSystem { session: RefCell::new(Some(original.clone())), panicking_prompt: Some(2), ..Default::default() };
        let backup = scratch("panic");
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            start_windows(&sys, &start_targets(), &backup, |_| {})
        }));
        assert!(run.is_err());
        assert_eq!(*sys.session.borrow(), Some(original));
        assert!(!backup.exists());
    }

    #[test]
    fn blocked_or_unknown_sessions_send_nothing() {
        let backup = scratch("blocked");
        let open = FakeSystem { session: RefCell::new(Some(credential("ide@x.com", "1//ide"))), ide_opens_after: Some(0), ..Default::default() };
        let closed_first = crate::i18n::with_language("es", || {
            start_windows(&open, &start_targets(), &backup, |_| {}).err()
        });
        assert_eq!(closed_first.as_deref(), Some("Cierra Antigravity.exe antes de iniciar las ventanas"));
        let unknown = StoredCredential { blob: "not json".into(), user_name: None, comment: None, persist: 2 };
        let odd = FakeSystem { session: RefCell::new(Some(unknown.clone())), ..Default::default() };
        assert_eq!(start_windows(&odd, &start_targets(), &backup, |_| {}).err().as_deref(), Some(unknown_session().as_str()));
        let none = FakeSystem::default();
        assert_eq!(start_windows(&none, &start_targets(), &backup, |_| {}).err().as_deref(), Some(no_session().as_str()));
        assert!(open.prompts.borrow().is_empty() && odd.prompts.borrow().is_empty());
        assert_eq!(*odd.session.borrow(), Some(unknown));
        assert!(!backup.exists());
    }

    #[test]
    fn recovery_keeps_the_backup_when_the_session_cannot_be_read() {
        let backup = scratch("recover");
        let saved = SessionBackup { original: credential("ide@x.com", "1//ide"), swapped: vec![fingerprint("1//a")] };
        write_backup(&backup, &saved).unwrap();

        let unreadable = FakeSystem { read_fails: true, ..Default::default() };
        assert!(recover_interrupted_run(&unreadable, &backup).is_none());
        assert!(backup.exists());

        let untouched = FakeSystem { session: RefCell::new(Some(credential("ide@x.com", "1//ide"))), ..Default::default() };
        assert!(recover_interrupted_run(&untouched, &backup).is_none());
        assert!(!backup.exists());
        assert_eq!(*untouched.session.borrow(), Some(credential("ide@x.com", "1//ide")));
    }
}
