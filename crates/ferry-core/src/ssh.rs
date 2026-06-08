//! Minimal SSH client for the terminal tab, built on `russh` (pure-Rust, async).
//!
//! A session runs on a shared background runtime. The UI talks to it over two
//! channels: it pushes keystrokes / resizes in via [`SshHandle::send_input`] /
//! [`SshHandle::resize`], and drains terminal bytes + status out via
//! [`SshHandle::try_event`] (fed into a `vt100` parser on the UI side).

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::OnceLock;
use tokio::sync::mpsc;

/// How to authenticate to the host.
#[derive(Clone)]
pub enum SshAuth {
    Password(String),
    /// Private-key file (OpenSSH format) + optional passphrase.
    Key { path: std::path::PathBuf, passphrase: Option<String> },
}

/// Everything needed to open a session.
#[derive(Clone)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    /// Optional jump host (ProxyJump): connect through it via direct-tcpip.
    pub jump: Option<Box<SshConfig>>,
    /// Request X11 forwarding and splice forwarded channels to a local X server.
    pub x11: bool,
}

/// Generate a throwaway 128-bit MIT-MAGIC-COOKIE-1 (hex) for X11 forwarding.
fn gen_x11_cookie() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x1234_5678);
    let mut x = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut out = String::with_capacity(32);
    for _ in 0..16 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push_str(&format!("{:02x}", (x & 0xff) as u8));
    }
    out
}

/// Which authentication a saved session uses.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AuthKind {
    #[default]
    Password,
    Key,
}

/// A saved session. Secrets are stored DPAPI-encrypted (Windows), never plain.
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedSession {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: AuthKind,
    /// Optional folder/group label for organizing the session list ("" = ungrouped).
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub key_path: String,
    /// DPAPI-encrypted password (hex), empty if not saved.
    #[serde(default)]
    pub password_enc: String,
    /// DPAPI-encrypted private-key passphrase (hex), empty if not saved.
    #[serde(default)]
    pub passphrase_enc: String,
    // --- Optional jump host (ProxyJump); jump_host == "" means none. ---
    #[serde(default)]
    pub jump_host: String,
    #[serde(default)]
    pub jump_port: u16,
    #[serde(default)]
    pub jump_user: String,
    #[serde(default)]
    pub jump_auth: AuthKind,
    #[serde(default)]
    pub jump_key_path: String,
    #[serde(default)]
    pub jump_password_enc: String,
    #[serde(default)]
    pub jump_passphrase_enc: String,
    /// Local port forwards (-L) started automatically on connect.
    #[serde(default)]
    pub forwards: Vec<ForwardSpec>,
    /// Commands to run automatically after connecting (one per line).
    #[serde(default)]
    pub on_connect: String,
    /// Request X11 forwarding (needs a local X server).
    #[serde(default)]
    pub x11: bool,
}

/// Encrypt a secret for at-rest storage (Windows DPAPI, hex-encoded). Returns
/// "" for empty input or on non-Windows / failure (i.e. nothing is stored).
pub fn encrypt_secret(plain: &str) -> String {
    if plain.is_empty() {
        return String::new();
    }
    #[cfg(windows)]
    {
        dpapi::protect(plain).map(|b| to_hex(&b)).unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

fn ai_key_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.config_dir().join("ai_key"))
}

/// Load the saved Anthropic API key (DPAPI-decrypted), if any.
pub fn load_ai_key() -> Option<String> {
    let enc = std::fs::read_to_string(ai_key_path()?).ok()?;
    decrypt_secret(enc.trim())
}

/// Persist the Anthropic API key DPAPI-encrypted (empty clears it).
pub fn save_ai_key(plain: &str) {
    let Some(path) = ai_key_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, encrypt_secret(plain));
}

fn ai_key_path_for(provider: &str) -> Option<std::path::PathBuf> {
    // Keep provider id filesystem-safe.
    let safe: String = provider
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.config_dir().join(format!("ai_key_{safe}")))
}

/// Load the DPAPI-decrypted API key for a specific provider id, if any.
/// Falls back to the legacy single-key file for the `anthropic` provider.
pub fn load_ai_key_for(provider: &str) -> Option<String> {
    if let Some(path) = ai_key_path_for(provider) {
        if let Ok(enc) = std::fs::read_to_string(&path) {
            if let Some(k) = decrypt_secret(enc.trim()) {
                return Some(k);
            }
        }
    }
    if provider == "anthropic" {
        return load_ai_key(); // migrate the original single-key file
    }
    None
}

/// Persist the API key for a specific provider id, DPAPI-encrypted.
pub fn save_ai_key_for(provider: &str, plain: &str) {
    let Some(path) = ai_key_path_for(provider) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, encrypt_secret(plain));
}

fn ai_prefs_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.config_dir().join("ai_prefs.toml"))
}

#[derive(Serialize, Deserialize, Default)]
struct AiPrefs {
    provider: String,
    base_url: String,
    model: String,
}

/// Load saved AI provider prefs as (provider_id, base_url, model); empty if none.
pub fn load_ai_prefs() -> (String, String, String) {
    let empty = (String::new(), String::new(), String::new());
    let Some(path) = ai_prefs_path() else {
        return empty;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return empty;
    };
    toml::from_str::<AiPrefs>(&text)
        .map(|a| (a.provider, a.base_url, a.model))
        .unwrap_or(empty)
}

/// Persist AI provider prefs (provider id, base URL, model). Non-secret.
pub fn save_ai_prefs(provider: &str, base_url: &str, model: &str) {
    let Some(path) = ai_prefs_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let prefs = AiPrefs {
        provider: provider.to_string(),
        base_url: base_url.to_string(),
        model: model.to_string(),
    };
    if let Ok(text) = toml::to_string_pretty(&prefs) {
        let _ = std::fs::write(path, text);
    }
}

/// Decrypt a secret produced by [`encrypt_secret`]; `None` if empty / fails.
pub fn decrypt_secret(enc: &str) -> Option<String> {
    if enc.is_empty() {
        return None;
    }
    #[cfg(windows)]
    {
        dpapi::unprotect(&from_hex(enc)?)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(windows)]
fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

#[cfg(windows)]
mod dpapi {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB,
    };

    pub fn protect(plain: &str) -> Option<Vec<u8>> {
        unsafe {
            let mut data = plain.as_bytes().to_vec();
            let input = CRYPT_INTEGER_BLOB {
                cbData: data.len() as u32,
                pbData: data.as_mut_ptr(),
            };
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptProtectData(&input, PCWSTR::null(), None, None, None, 0, &mut out).ok()?;
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
            Some(bytes)
        }
    }

    pub fn unprotect(cipher: &[u8]) -> Option<String> {
        unsafe {
            let mut data = cipher.to_vec();
            let input = CRYPT_INTEGER_BLOB {
                cbData: data.len() as u32,
                pbData: data.as_mut_ptr(),
            };
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptUnprotectData(&input, None, None, None, None, 0, &mut out).ok()?;
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
            String::from_utf8(bytes).ok()
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct SessionsFile {
    #[serde(default)]
    sessions: Vec<SavedSession>,
}

fn sessions_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.config_dir().join("ssh_sessions.toml"))
}

/// Persisted terminal UI preferences.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
    theme: usize,
    font_size: f32,
    scrollback: usize,
}
impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: 0,
            font_size: 14.0,
            scrollback: 5000,
        }
    }
}

fn prefs_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.config_dir().join("terminal_prefs.toml"))
}

/// Load (theme index, font size, scrollback lines); defaults if unset.
pub fn load_prefs() -> (usize, f32, usize) {
    let prefs = prefs_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| toml::from_str::<Prefs>(&t).ok())
        .unwrap_or_default();
    let font = if (6.0..=40.0).contains(&prefs.font_size) {
        prefs.font_size
    } else {
        14.0
    };
    let scrollback = prefs.scrollback.clamp(200, 200_000);
    (prefs.theme, font, scrollback)
}

/// Persist terminal UI preferences.
pub fn save_prefs(theme: usize, font_size: f32, scrollback: usize) {
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let prefs = Prefs {
        theme,
        font_size,
        scrollback,
    };
    if let Ok(text) = toml::to_string_pretty(&prefs) {
        let _ = std::fs::write(path, text);
    }
}

/// Directory where recorded terminal session logs are written.
pub fn session_log_dir() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.data_local_dir().join("session_logs"))
}

/// A reusable command snippet (workflow), searchable in the palette.
#[derive(Clone, Serialize, Deserialize)]
pub struct Snippet {
    pub name: String,
    pub command: String,
}

#[derive(Default, Serialize, Deserialize)]
struct SnippetsFile {
    #[serde(default)]
    snippets: Vec<Snippet>,
}

fn snippets_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.config_dir().join("snippets.toml"))
}

/// Load saved command snippets (empty if none / unreadable).
pub fn load_snippets() -> Vec<Snippet> {
    let Some(path) = snippets_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    toml::from_str::<SnippetsFile>(&text)
        .map(|f| f.snippets)
        .unwrap_or_default()
}

/// An output trigger: a regex over terminal output with optional actions.
#[derive(Clone, Serialize, Deserialize)]
pub struct Trigger {
    pub pattern: String,
    /// Highlight matches in this RGB color (None = no highlight).
    #[serde(default)]
    pub color: Option<[u8; 3]>,
    /// Auto-respond: text sent to the shell when a line matches (empty = none).
    #[serde(default)]
    pub send: String,
    /// Surface a notice in the status line on match.
    #[serde(default)]
    pub notify: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
}
fn yes() -> bool {
    true
}

#[derive(Default, Serialize, Deserialize)]
struct TriggersFile {
    #[serde(default)]
    triggers: Vec<Trigger>,
}

fn triggers_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.config_dir().join("triggers.toml"))
}

/// Load saved output triggers.
pub fn load_triggers() -> Vec<Trigger> {
    let Some(path) = triggers_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    toml::from_str::<TriggersFile>(&text)
        .map(|f| f.triggers)
        .unwrap_or_default()
}

/// Persist output triggers.
pub fn save_triggers(triggers: &[Trigger]) {
    let Some(path) = triggers_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = TriggersFile {
        triggers: triggers.to_vec(),
    };
    if let Ok(text) = toml::to_string_pretty(&file) {
        let _ = std::fs::write(path, text);
    }
}

/// Persist command snippets.
pub fn save_snippets(snippets: &[Snippet]) {
    let Some(path) = snippets_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = SnippetsFile {
        snippets: snippets.to_vec(),
    };
    if let Ok(text) = toml::to_string_pretty(&file) {
        let _ = std::fs::write(path, text);
    }
}

fn notebook_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|p| p.config_dir().join("notebook.md"))
}

/// Default notebook shown the first time the runnable-markdown panel opens.
pub const DEFAULT_NOTEBOOK: &str = "# Ferry 笔记本\n\n\
可运行的 Markdown：以 `$ ` 开头的行，或 ``` 围起来的代码块，会出现 ▶ 按钮，\n\
点击即把命令发送到当前终端标签。\n\n\
## 示例\n\n\
$ uname -a\n\n\
查看磁盘占用：\n\n\
```\ndf -h\ndu -sh *\n```\n";

/// Load the runnable-markdown notebook (returns the default text if none saved).
pub fn load_notebook() -> String {
    notebook_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_else(|| DEFAULT_NOTEBOOK.to_string())
}

/// Persist the runnable-markdown notebook.
pub fn save_notebook(text: &str) {
    let Some(path) = notebook_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, text);
}

/// Load saved SSH sessions (empty if none / unreadable).
pub fn load_sessions() -> Vec<SavedSession> {
    let Some(path) = sessions_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    toml::from_str::<SessionsFile>(&text)
        .map(|f| f.sessions)
        .unwrap_or_default()
}

impl SavedSession {
    /// A session with sensible empty defaults (password auth, no jump/forwards).
    fn new_basic(name: String, host: String, port: u16, user: String, group: &str) -> Self {
        SavedSession {
            name,
            host,
            port,
            user,
            auth: AuthKind::Password,
            group: group.to_string(),
            key_path: String::new(),
            password_enc: String::new(),
            passphrase_enc: String::new(),
            jump_host: String::new(),
            jump_port: 0,
            jump_user: String::new(),
            jump_auth: AuthKind::Password,
            jump_key_path: String::new(),
            jump_password_enc: String::new(),
            jump_passphrase_enc: String::new(),
            forwards: Vec::new(),
            on_connect: String::new(),
            x11: false,
        }
    }
}

/// Import sessions from `~/.ssh/config` (Host blocks; wildcards skipped).
pub fn import_ssh_config() -> Vec<SavedSession> {
    let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()) else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(home.join(".ssh").join("config")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur: Option<SavedSession> = None;
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let mut parts = l.splitn(2, |c: char| c.is_whitespace() || c == '=');
        let key = parts.next().unwrap_or("").to_ascii_lowercase();
        let val = parts.next().unwrap_or("").trim().trim_start_matches('=').trim();
        match key.as_str() {
            "host" => {
                if let Some(s) = cur.take() {
                    out.push(s);
                }
                let name = val
                    .split_whitespace()
                    .find(|p| !p.contains('*') && !p.contains('?'));
                cur = name.map(|n| SavedSession::new_basic(n.into(), n.into(), 22, String::new(), "ssh config"));
            }
            "hostname" => {
                if let Some(s) = cur.as_mut() {
                    s.host = val.to_string();
                }
            }
            "port" => {
                if let (Some(s), Ok(p)) = (cur.as_mut(), val.parse()) {
                    s.port = p;
                }
            }
            "user" => {
                if let Some(s) = cur.as_mut() {
                    s.user = val.to_string();
                }
            }
            "identityfile" => {
                if let Some(s) = cur.as_mut() {
                    s.key_path = expand_tilde(val, &home);
                    s.auth = AuthKind::Key;
                }
            }
            "proxyjump" => {
                if let Some(s) = cur.as_mut() {
                    parse_proxyjump(val, s);
                }
            }
            _ => {}
        }
    }
    if let Some(s) = cur.take() {
        out.push(s);
    }
    out.retain(|s| !s.host.trim().is_empty());
    out
}

fn expand_tilde(p: &str, home: &std::path::Path) -> String {
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        home.join(rest).display().to_string()
    } else {
        p.to_string()
    }
}

fn parse_proxyjump(val: &str, s: &mut SavedSession) {
    let hop = val.split(',').next().unwrap_or(val).trim();
    if hop.is_empty() || hop.eq_ignore_ascii_case("none") {
        return;
    }
    let (user, rest) = match hop.split_once('@') {
        Some((u, r)) => (u.to_string(), r),
        None => (String::new(), hop),
    };
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().unwrap_or(22)),
        None => (rest.to_string(), 22),
    };
    s.jump_host = host;
    s.jump_user = user;
    s.jump_port = port;
}

/// Import saved sessions from PuTTY's registry (Windows). PuTTY `.ppk` keys are
/// not OpenSSH-compatible, so key sessions are imported as password auth.
pub fn import_putty() -> Vec<SavedSession> {
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let Ok(sessions) = hkcu.open_subkey(r"Software\SimonTatham\PuTTY\Sessions") else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for name in sessions.enum_keys().flatten() {
            let Ok(k) = sessions.open_subkey(&name) else {
                continue;
            };
            let host: String = k.get_value("HostName").unwrap_or_default();
            if host.trim().is_empty() {
                continue;
            }
            let port: u32 = k.get_value("PortNumber").unwrap_or(22);
            let user: String = k.get_value("UserName").unwrap_or_default();
            out.push(SavedSession::new_basic(
                putty_decode(&name),
                host,
                port.clamp(1, 65535) as u16,
                user,
                "PuTTY",
            ));
        }
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// PuTTY registry session names percent-encode reserved characters.
#[cfg(windows)]
fn putty_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(byte) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Persist saved SSH sessions.
pub fn save_sessions(sessions: &[SavedSession]) {
    let Some(path) = sessions_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = SessionsFile {
        sessions: sessions.to_vec(),
    };
    if let Ok(text) = toml::to_string_pretty(&file) {
        let _ = std::fs::write(path, text);
    }
}

/// UI -> session.
pub enum SshInput {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    /// Answers to a keyboard-interactive [`SshEvent::AuthPrompt`].
    AuthAnswers(Vec<String>),
}

/// Session -> UI.
#[derive(Debug)]
pub enum SshEvent {
    Connected,
    Data(Vec<u8>),
    /// The remote shell exited cleanly (don't auto-reconnect).
    Exited,
    Closed,
    Error(String),
    /// Keyboard-interactive challenge (e.g. 2FA code): (prompt, echo) per field.
    AuthPrompt {
        instruction: String,
        prompts: Vec<(String, bool)>,
    },
}

/// Handle the UI keeps for one SSH session.
pub struct SshHandle {
    input: mpsc::UnboundedSender<SshInput>,
    events: crossbeam_channel::Receiver<SshEvent>,
}

impl SshHandle {
    pub fn send_input(&self, data: Vec<u8>) {
        let _ = self.input.send(SshInput::Data(data));
    }
    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.input.send(SshInput::Resize { cols, rows });
    }
    pub fn send_auth(&self, answers: Vec<String>) {
        let _ = self.input.send(SshInput::AuthAnswers(answers));
    }
    pub fn try_event(&self) -> Option<SshEvent> {
        self.events.try_recv().ok()
    }
}

/// One multi-threaded runtime shared by all SSH sessions.
static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
fn runtime() -> &'static tokio::runtime::Runtime {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build ssh runtime")
    })
}

/// Open an SSH session with an initial terminal size; returns immediately.
pub fn connect(cfg: SshConfig, cols: u16, rows: u16) -> SshHandle {
    let (in_tx, in_rx) = mpsc::unbounded_channel::<SshInput>();
    let (ev_tx, ev_rx) = crossbeam_channel::unbounded::<SshEvent>();
    runtime().spawn(async move {
        if let Err(e) = run_session(cfg, cols, rows, in_rx, &ev_tx).await {
            let _ = ev_tx.send(SshEvent::Error(e.to_string()));
        }
        let _ = ev_tx.send(SshEvent::Closed);
    });
    SshHandle { input: in_tx, events: ev_rx }
}

/// Open a LOCAL shell (cmd / PowerShell / WSL) in a PTY, exposed through the same
/// [`SshHandle`] interface so the terminal UI treats it like any session.
pub fn connect_local(program: String, cols: u16, rows: u16) -> SshHandle {
    let (in_tx, in_rx) = mpsc::unbounded_channel::<SshInput>();
    let (ev_tx, ev_rx) = crossbeam_channel::unbounded::<SshEvent>();
    // Run entirely on plain OS threads (not the tokio runtime) — ConPTY blocking
    // I/O wants real threads, matching how wezterm (portable-pty's own app) does it.
    std::thread::spawn(move || {
        if let Err(e) = local_pty_run(program, cols, rows, in_rx, &ev_tx) {
            let _ = ev_tx.send(SshEvent::Error(e.to_string()));
        }
        let _ = ev_tx.send(SshEvent::Closed);
    });
    SshHandle {
        input: in_tx,
        events: ev_rx,
    }
}

fn local_pty_run(
    program: String,
    cols: u16,
    rows: u16,
    mut input: mpsc::UnboundedReceiver<SshInput>,
    ev: &crossbeam_channel::Sender<SshEvent>,
) -> Result<(), BoxErr> {
    let mut command = std::process::Command::new(&program);
    // std Command inherits the parent environment automatically.
    if let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()) {
        command.current_dir(home);
    }
    let mut proc = conpty::Process::spawn(command)
        .map_err(|e| -> BoxErr { format!("启动失败: {e}").into() })?;
    let _ = proc.resize(cols as i16, rows as i16);
    let reader = proc
        .output()
        .map_err(|e| -> BoxErr { format!("{e}").into() })?;
    let mut writer = proc
        .input()
        .map_err(|e| -> BoxErr { format!("{e}").into() })?;
    let _ = ev.send(SshEvent::Connected);

    // `conpty::Process` isn't Send, so it stays on this thread (input loop). The
    // reader pipe IS Send → read it on a sub-thread that emits Data events.
    let ev_reader = ev.clone();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut reader = reader;
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ev_reader.send(SshEvent::Data(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = ev_reader.send(SshEvent::Data(
            "\r\n\x1b[33m[Ferry] 本地终端已结束\x1b[0m\r\n".as_bytes().to_vec(),
        ));
        let _ = ev_reader.send(SshEvent::Exited);
    });

    // Input loop on this thread (owns proc + writer). Ends when the UI handle drops.
    use std::io::Write;
    while let Some(inp) = input.blocking_recv() {
        match inp {
            SshInput::Data(bytes) => {
                let _ = writer.write_all(&bytes);
                let _ = writer.flush();
            }
            SshInput::Resize { cols, rows } => {
                let _ = proc.resize(cols as i16, rows as i16);
            }
            SshInput::AuthAnswers(_) => {}
        }
    }
    let _ = proc.exit(0);
    Ok(())
}

/// Trust-on-first-use host-key store (host:port -> SHA256 fingerprint), kept in
/// `known_hosts.toml` next to the saved sessions.
mod known_hosts {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// Serializes read-modify-write so concurrent connects don't clobber the file.
    static LOCK: Mutex<()> = Mutex::new(());

    pub enum Verdict {
        Match,
        New,
        Mismatch(String), // the previously recorded fingerprint
    }

    fn path() -> Option<std::path::PathBuf> {
        directories::ProjectDirs::from("dev", "ferry", "ferry")
            .map(|p| p.config_dir().join("known_hosts.toml"))
    }

    fn load() -> BTreeMap<String, String> {
        let Some(p) = path() else {
            return BTreeMap::new();
        };
        let Ok(text) = std::fs::read_to_string(p) else {
            return BTreeMap::new();
        };
        toml::from_str(&text).unwrap_or_default()
    }

    fn store(map: &BTreeMap<String, String>) {
        let Some(p) = path() else {
            return;
        };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = toml::to_string_pretty(map) {
            let _ = std::fs::write(p, text);
        }
    }

    /// Compare a presented fingerprint against the record for `host`.
    pub fn check(host: &str, fp: &str) -> Verdict {
        let _g = LOCK.lock().unwrap();
        match load().get(host) {
            Some(known) if known == fp => Verdict::Match,
            Some(known) => Verdict::Mismatch(known.clone()),
            None => Verdict::New,
        }
    }

    /// Record a first-seen fingerprint for `host`.
    pub fn record(host: &str, fp: &str) {
        let _g = LOCK.lock().unwrap();
        let mut map = load();
        map.insert(host.to_string(), fp.to_string());
        store(&map);
    }

    /// All recorded (host:port, fingerprint) pairs, sorted by host.
    pub fn list() -> Vec<(String, String)> {
        let _g = LOCK.lock().unwrap();
        load().into_iter().collect()
    }

    /// Forget a host's recorded key (so the next connect re-records TOFU).
    pub fn remove(host: &str) {
        let _g = LOCK.lock().unwrap();
        let mut map = load();
        map.remove(host);
        store(&map);
    }
}

/// List recorded known-host fingerprints as (host:port, sha256-fp).
pub fn list_known_hosts() -> Vec<(String, String)> {
    known_hosts::list()
}

/// Remove a recorded host key (next connect will TOFU-record afresh).
pub fn remove_known_host(host: &str) {
    known_hosts::remove(host);
}

/// Verifies the server key against the TOFU store: records on first sight,
/// accepts on match, rejects (and explains via `mismatch`) on change. Also
/// services incoming `-R` forwarded channels.
struct Handler {
    host_port: String,
    mismatch: Arc<std::sync::Mutex<Option<String>>>,
    /// `-R` forwards (Remote kind): server bind port -> local target.
    remote_forwards: Vec<ForwardSpec>,
    /// X11 display to forward to (Some(n) → 127.0.0.1:600n); None = disabled.
    x11_display: Option<u32>,
}

impl russh::client::Handler for Handler {
    type Error = russh::Error;

    /// A connection hit a `-R` forwarded port on the server: open it back to the
    /// configured local target and splice the two together.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        let target = self
            .remote_forwards
            .iter()
            .find(|f| f.local_port as u32 == connected_port)
            .map(|f| format!("{}:{}", f.remote_host, f.remote_port));
        let _ = connected_address;
        if let Some(target) = target {
            runtime().spawn(async move {
                if let Ok(mut local) = tokio::net::TcpStream::connect(&target).await {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
                }
            });
        }
        Ok(())
    }

    /// A remote GUI app opened an X11 channel: splice it to the local X server
    /// (127.0.0.1:600<display>, e.g. VcXsrv / Xming / X410).
    async fn server_channel_open_x11(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        if let Some(display) = self.x11_display {
            let port = 6000u16 + display as u16;
            runtime().spawn(async move {
                if let Ok(mut local) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
                }
            });
        }
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::ssh_key::PublicKey,
    ) -> Result<bool, Self::Error> {
        let fp = server_public_key
            .fingerprint(russh::keys::ssh_key::HashAlg::Sha256)
            .to_string();
        match known_hosts::check(&self.host_port, &fp) {
            known_hosts::Verdict::Match => Ok(true),
            known_hosts::Verdict::New => {
                known_hosts::record(&self.host_port, &fp);
                Ok(true)
            }
            known_hosts::Verdict::Mismatch(expected) => {
                *self.mismatch.lock().unwrap() = Some(format!(
                    "⚠ 主机密钥已变更，可能存在中间人攻击！\n已记录: {expected}\n本次: {fp}\n如确认是主机本身更换了密钥，请删除 known_hosts.toml 中 \"{}\" 的条目后重连。",
                    self.host_port
                ));
                Ok(false)
            }
        }
    }
}

/// ZMODEM header preamble (`ZPAD ZPAD ZDLE ZHEX`) that starts an rz/sz transfer.
fn is_zmodem_start(b: &[u8]) -> bool {
    b.windows(4).any(|w| w == b"**\x18B")
}

/// Cancel sequence (8x CAN + 8x BS) that aborts a pending rz/sz on the server.
const ZMODEM_CANCEL: &[u8] = &[
    0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
];
const ZMODEM_NOTICE: &str =
    "\r\n\x1b[33m[Ferry] 检测到 rz/sz (ZMODEM)，已自动取消。请改用右侧 📁 SFTP 面板传文件。\x1b[0m\r\n";

async fn run_session(
    cfg: SshConfig,
    cols: u16,
    rows: u16,
    mut input: mpsc::UnboundedReceiver<SshInput>,
    ev: &crossbeam_channel::Sender<SshEvent>,
) -> Result<(), russh::Error> {
    let mut conn = match connect_only_rf(&cfg, Vec::new()).await {
        Ok(c) => c,
        Err(e) => {
            let _ = ev.send(SshEvent::Error(e));
            return Ok(());
        }
    };
    // Interactive auth so 2FA / keyboard-interactive prompts can reach the UI.
    if let Err(e) = do_auth(
        &mut conn.handle,
        &cfg,
        AuthInteract::Interactive {
            ev,
            input: &mut input,
        },
    )
    .await
    {
        let _ = ev.send(SshEvent::Error(e));
        return Ok(());
    }

    // `conn` (and its jump-host keepalive chain) must live for the whole session.
    let channel = conn.handle.channel_open_session().await?;
    channel
        .request_pty(false, "xterm-256color", cols as u32, rows as u32, 0, 0, &[])
        .await?;
    if cfg.x11 {
        // Forwarded X11 channels are spliced to the local X server by the Handler.
        let cookie = gen_x11_cookie();
        let _ = channel
            .request_x11(false, false, "MIT-MAGIC-COOKIE-1", cookie.as_str(), 0)
            .await;
    }
    channel.request_shell(false).await?;
    let _ = ev.send(SshEvent::Connected);

    let mut channel = channel;
    let mut last_zcancel: Option<std::time::Instant> = None;
    loop {
        tokio::select! {
            msg = channel.wait() => {
                match msg {
                    Some(russh::ChannelMsg::Data { data }) => {
                        let bytes = data.to_vec();
                        // Detect rz/sz (ZMODEM) and cancel it cleanly: Ferry transfers
                        // via SFTP, and an sz with no terminal-side receiver would flood
                        // the session with binary frames and hang it.
                        if is_zmodem_start(&bytes)
                            && last_zcancel.map_or(true, |t| t.elapsed().as_secs() >= 2)
                        {
                            let _ = channel.data(ZMODEM_CANCEL).await;
                            let _ = ev.send(SshEvent::Data(ZMODEM_NOTICE.as_bytes().to_vec()));
                            last_zcancel = Some(std::time::Instant::now());
                        }
                        let _ = ev.send(SshEvent::Data(bytes));
                    }
                    Some(russh::ChannelMsg::ExtendedData { data, .. }) => {
                        let _ = ev.send(SshEvent::Data(data.to_vec()));
                    }
                    Some(russh::ChannelMsg::ExitStatus { .. }) => {
                        let _ = ev.send(SshEvent::Exited); // clean shell exit
                    }
                    Some(russh::ChannelMsg::Eof)
                    | Some(russh::ChannelMsg::Close)
                    | None => break,
                    _ => {}
                }
            }
            inp = input.recv() => {
                match inp {
                    Some(SshInput::Data(bytes)) => {
                        channel.data(&bytes[..]).await?;
                    }
                    Some(SshInput::Resize { cols, rows }) => {
                        let _ = channel
                            .window_change(cols as u32, rows as u32, 0, 0)
                            .await;
                    }
                    Some(SshInput::AuthAnswers(_)) => {} // only relevant during auth
                    None => break,
                }
            }
        }
    }
    Ok(())
}

type ClientHandle = russh::client::Handle<Handler>;
type BoxErr = Box<dyn std::error::Error + Send + Sync>;

/// An authenticated session plus any jump host(s) kept alive beneath it. The
/// `_keepalive` chain must outlive `handle` (dropping a jump closes its tunnel).
struct Connected {
    handle: ClientHandle,
    _keepalive: Option<Box<Connected>>,
}

/// Connect + authenticate with stored creds (keyboard-interactive auto-answered
/// with the password). Used by SFTP / tunnels and by ProxyJump hops.
fn connect_and_auth(
    cfg: &SshConfig,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Connected, String>> + Send + '_>> {
    connect_and_auth_rf(cfg, Vec::new())
}

fn connect_and_auth_rf(
    cfg: &SshConfig,
    remote_forwards: Vec<ForwardSpec>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Connected, String>> + Send + '_>> {
    Box::pin(async move {
        let mut conn = connect_only_rf(cfg, remote_forwards).await?;
        do_auth(&mut conn.handle, cfg, AuthInteract::Auto).await?;
        Ok(conn)
    })
}

/// Connect (host-key check + ProxyJump) WITHOUT authenticating the target — the
/// caller runs [`do_auth`] so it can choose how keyboard-interactive is answered.
fn connect_only_rf(
    cfg: &SshConfig,
    remote_forwards: Vec<ForwardSpec>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Connected, String>> + Send + '_>> {
    Box::pin(async move {
        let config = Arc::new(russh::client::Config {
            keepalive_interval: Some(std::time::Duration::from_secs(30)),
            keepalive_max: 3,
            ..Default::default()
        });
        let mismatch = Arc::new(std::sync::Mutex::new(None));
        let handler = Handler {
            host_port: format!("{}:{}", cfg.host, cfg.port),
            mismatch: mismatch.clone(),
            remote_forwards,
            x11_display: if cfg.x11 { Some(0) } else { None },
        };

        let (handle, keepalive): (ClientHandle, Option<Box<Connected>>) =
            if let Some(jump) = &cfg.jump {
                // Authenticate to the jump host, then tunnel to the target over it.
                let jconn = connect_and_auth(jump).await?;
                let chan = jconn
                    .handle
                    .channel_open_direct_tcpip(cfg.host.clone(), cfg.port as u32, "127.0.0.1", 0)
                    .await
                    .map_err(|e| format!("跳板机转发失败: {e}"))?;
                let stream = chan.into_stream();
                match russh::client::connect_stream(config, stream, handler).await {
                    Ok(h) => (h, Some(Box::new(jconn))),
                    Err(e) => {
                        if let Some(msg) = mismatch.lock().unwrap().take() {
                            return Err(msg);
                        }
                        return Err(format!("经跳板机连接失败: {e}"));
                    }
                }
            } else {
                match russh::client::connect(config, (cfg.host.as_str(), cfg.port), handler).await {
                    Ok(h) => (h, None),
                    Err(e) => {
                        if let Some(msg) = mismatch.lock().unwrap().take() {
                            return Err(msg);
                        }
                        return Err(format!("连接失败: {e}"));
                    }
                }
            };
        Ok(Connected {
            handle,
            _keepalive: keepalive,
        })
    })
}

/// How keyboard-interactive prompts get answered.
enum AuthInteract<'a> {
    /// Auto-answer password-like prompts with the configured password.
    Auto,
    /// Round-trip prompts to the UI (for 2FA codes etc.).
    Interactive {
        ev: &'a crossbeam_channel::Sender<SshEvent>,
        input: &'a mut mpsc::UnboundedReceiver<SshInput>,
    },
}

fn looks_like_password(prompt: &str) -> bool {
    let p = prompt.to_lowercase();
    p.contains("password") || p.contains("passphrase") || prompt.contains("密码")
}

/// Authenticate `handle` for `cfg`: publickey/password first, then keyboard-
/// interactive (PAM password and/or 2FA) answered per `interact`.
async fn do_auth(
    handle: &mut ClientHandle,
    cfg: &SshConfig,
    mut interact: AuthInteract<'_>,
) -> Result<(), String> {
    let ok = match &cfg.auth {
        SshAuth::Password(pass) => handle
            .authenticate_password(cfg.user.clone(), pass.clone())
            .await
            .map_err(|e| format!("认证错误: {e}"))?
            .success(),
        SshAuth::Key { path, passphrase } => {
            let key = russh::keys::load_secret_key(path, passphrase.as_deref())
                .map_err(|e| format!("私钥加载失败: {e}"))?;
            let hash = handle
                .best_supported_rsa_hash()
                .await
                .map_err(|e| format!("{e}"))?
                .flatten();
            handle
                .authenticate_publickey(
                    cfg.user.clone(),
                    russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await
                .map_err(|e| format!("认证错误: {e}"))?
                .success()
        }
    };
    if ok {
        return Ok(());
    }

    // Fallback: keyboard-interactive (servers with PAM password and/or 2FA).
    let pass = if let SshAuth::Password(p) = &cfg.auth {
        p.clone()
    } else {
        String::new()
    };
    let mut resp = handle
        .authenticate_keyboard_interactive_start(cfg.user.clone(), None)
        .await
        .map_err(|e| format!("认证错误: {e}"))?;
    loop {
        match resp {
            russh::client::KeyboardInteractiveAuthResponse::Success => return Ok(()),
            russh::client::KeyboardInteractiveAuthResponse::Failure { .. } => {
                return Err("认证失败（用户名 / 密码 / 验证码不正确）".to_string());
            }
            russh::client::KeyboardInteractiveAuthResponse::InfoRequest {
                instructions,
                prompts,
                ..
            } => {
                let answers = answer_prompts(&mut interact, &pass, &instructions, &prompts).await?;
                resp = handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                    .map_err(|e| format!("认证错误: {e}"))?;
            }
        }
    }
}

async fn answer_prompts(
    interact: &mut AuthInteract<'_>,
    pass: &str,
    instructions: &str,
    prompts: &[russh::client::Prompt],
) -> Result<Vec<String>, String> {
    match interact {
        AuthInteract::Auto => Ok(prompts
            .iter()
            .map(|p| {
                if looks_like_password(&p.prompt) {
                    pass.to_string()
                } else {
                    String::new()
                }
            })
            .collect()),
        AuthInteract::Interactive { ev, input } => {
            // A lone password prompt is auto-answered with the stored password.
            if prompts.len() == 1 && looks_like_password(&prompts[0].prompt) && !pass.is_empty() {
                return Ok(vec![pass.to_string()]);
            }
            let ui_prompts: Vec<(String, bool)> =
                prompts.iter().map(|p| (p.prompt.clone(), p.echo)).collect();
            let _ = ev.send(SshEvent::AuthPrompt {
                instruction: instructions.to_string(),
                prompts: ui_prompts,
            });
            loop {
                match input.recv().await {
                    Some(SshInput::AuthAnswers(a)) => return Ok(a),
                    Some(_) => continue, // ignore stray input during auth
                    None => return Err("已取消".to_string()),
                }
            }
        }
    }
}

// --- SFTP ------------------------------------------------------------------

/// One remote directory entry.
#[derive(Debug, Clone)]
pub struct SftpEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Unix mtime (seconds); 0 if the server didn't report it.
    pub mtime: u64,
    /// Unix permission bits (e.g. 0o644); 0 if unknown.
    pub perms: u32,
}

/// UI -> SFTP session.
pub enum SftpCmd {
    List(String),
    Download { remote: String, local: std::path::PathBuf },
    Upload { local: std::path::PathBuf, remote: String },
    DownloadDir { remote: String, local: std::path::PathBuf },
    UploadDir { local: std::path::PathBuf, remote: String },
    Mkdir(String),
    Delete { path: String, is_dir: bool },
    Rename { from: String, to: String },
    Chmod { path: String, mode: u32 },
}

/// SFTP session -> UI.
#[derive(Debug)]
pub enum SftpEvent {
    Ready { cwd: String },
    Listing { path: String, entries: Vec<SftpEntry> },
    Progress { done: u64, total: u64 },
    Done(String),
    Error(String),
}

/// Handle the UI keeps for one SFTP session.
pub struct SftpHandle {
    cmd: mpsc::UnboundedSender<SftpCmd>,
    events: crossbeam_channel::Receiver<SftpEvent>,
}

impl SftpHandle {
    pub fn list(&self, path: impl Into<String>) {
        let _ = self.cmd.send(SftpCmd::List(path.into()));
    }
    pub fn download(&self, remote: impl Into<String>, local: std::path::PathBuf) {
        let _ = self.cmd.send(SftpCmd::Download { remote: remote.into(), local });
    }
    pub fn upload(&self, local: std::path::PathBuf, remote: impl Into<String>) {
        let _ = self.cmd.send(SftpCmd::Upload { local, remote: remote.into() });
    }
    pub fn download_dir(&self, remote: impl Into<String>, local: std::path::PathBuf) {
        let _ = self.cmd.send(SftpCmd::DownloadDir { remote: remote.into(), local });
    }
    pub fn upload_dir(&self, local: std::path::PathBuf, remote: impl Into<String>) {
        let _ = self.cmd.send(SftpCmd::UploadDir { local, remote: remote.into() });
    }
    pub fn mkdir(&self, path: impl Into<String>) {
        let _ = self.cmd.send(SftpCmd::Mkdir(path.into()));
    }
    pub fn delete(&self, path: impl Into<String>, is_dir: bool) {
        let _ = self.cmd.send(SftpCmd::Delete { path: path.into(), is_dir });
    }
    pub fn rename(&self, from: impl Into<String>, to: impl Into<String>) {
        let _ = self.cmd.send(SftpCmd::Rename { from: from.into(), to: to.into() });
    }
    pub fn chmod(&self, path: impl Into<String>, mode: u32) {
        let _ = self.cmd.send(SftpCmd::Chmod { path: path.into(), mode });
    }
    pub fn try_event(&self) -> Option<SftpEvent> {
        self.events.try_recv().ok()
    }
}

/// Open an SFTP session (its own connection, reusing the same credentials).
pub fn sftp_connect(cfg: SshConfig) -> SftpHandle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<SftpCmd>();
    let (ev_tx, ev_rx) = crossbeam_channel::unbounded::<SftpEvent>();
    runtime().spawn(async move {
        if let Err(e) = run_sftp(cfg, cmd_rx, &ev_tx).await {
            let _ = ev_tx.send(SftpEvent::Error(e.to_string()));
        }
    });
    SftpHandle { cmd: cmd_tx, events: ev_rx }
}

async fn run_sftp(
    cfg: SshConfig,
    mut cmd_rx: mpsc::UnboundedReceiver<SftpCmd>,
    ev: &crossbeam_channel::Sender<SftpEvent>,
) -> Result<(), BoxErr> {
    let conn = connect_and_auth(&cfg).await.map_err(|e| -> BoxErr { e.into() })?;
    let channel = conn.handle.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = russh_sftp::client::SftpSession::new(channel.into_stream()).await?;

    let cwd = sftp.canonicalize(".").await.unwrap_or_else(|_| ".".to_string());
    let _ = ev.send(SftpEvent::Ready { cwd: cwd.clone() });
    list_dir(&sftp, &cwd, ev).await;

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            SftpCmd::List(path) => list_dir(&sftp, &path, ev).await,
            SftpCmd::Download { remote, local } => match download(&sftp, &remote, &local, ev).await {
                Ok(()) => {
                    let _ = ev.send(SftpEvent::Done(format!("已下载到 {}", local.display())));
                }
                Err(e) => {
                    let _ = ev.send(SftpEvent::Error(format!("下载失败: {e}")));
                }
            },
            SftpCmd::Upload { local, remote } => match upload(&sftp, &local, &remote, ev).await {
                Ok(()) => {
                    let _ = ev.send(SftpEvent::Done(format!("已上传 {}", remote)));
                }
                Err(e) => {
                    let _ = ev.send(SftpEvent::Error(format!("上传失败: {e}")));
                }
            },
            SftpCmd::DownloadDir { remote, local } => {
                match download_dir(&sftp, &remote, &local, ev).await {
                    Ok(()) => {
                        let _ = ev.send(SftpEvent::Done(format!("已下载文件夹到 {}", local.display())));
                    }
                    Err(e) => {
                        let _ = ev.send(SftpEvent::Error(format!("下载文件夹失败: {e}")));
                    }
                }
            }
            SftpCmd::UploadDir { local, remote } => {
                match upload_dir(&sftp, &local, &remote, ev).await {
                    Ok(()) => {
                        let _ = ev.send(SftpEvent::Done(format!("已上传文件夹 {}", remote)));
                    }
                    Err(e) => {
                        let _ = ev.send(SftpEvent::Error(format!("上传文件夹失败: {e}")));
                    }
                }
            }
            SftpCmd::Mkdir(path) => match sftp.create_dir(&path).await {
                Ok(()) => {
                    let _ = ev.send(SftpEvent::Done("已新建文件夹".into()));
                }
                Err(e) => {
                    let _ = ev.send(SftpEvent::Error(format!("新建失败: {e}")));
                }
            },
            SftpCmd::Delete { path, is_dir } => {
                let r = if is_dir {
                    sftp.remove_dir(&path).await
                } else {
                    sftp.remove_file(&path).await
                };
                match r {
                    Ok(()) => {
                        let _ = ev.send(SftpEvent::Done("已删除".into()));
                    }
                    Err(e) => {
                        let _ = ev.send(SftpEvent::Error(format!("删除失败: {e}")));
                    }
                }
            }
            SftpCmd::Rename { from, to } => match sftp.rename(&from, &to).await {
                Ok(()) => {
                    let _ = ev.send(SftpEvent::Done("已重命名".into()));
                }
                Err(e) => {
                    let _ = ev.send(SftpEvent::Error(format!("重命名失败: {e}")));
                }
            },
            SftpCmd::Chmod { path, mode } => {
                // Fetch current attrs, override permissions, write back.
                let r = match sftp.metadata(path.clone()).await {
                    Ok(mut md) => {
                        md.permissions = Some(mode & 0o7777);
                        sftp.set_metadata(path, md).await
                    }
                    Err(e) => Err(e),
                };
                match r {
                    Ok(()) => {
                        let _ = ev.send(SftpEvent::Done(format!("已设置权限 {mode:o}")));
                    }
                    Err(e) => {
                        let _ = ev.send(SftpEvent::Error(format!("改权限失败: {e}")));
                    }
                }
            }
        }
    }
    Ok(())
}

async fn list_dir(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    ev: &crossbeam_channel::Sender<SftpEvent>,
) {
    match sftp.read_dir(path).await {
        Ok(rd) => {
            let mut entries: Vec<SftpEntry> = rd
                .map(|e| {
                    let md = e.metadata();
                    SftpEntry {
                        name: e.file_name(),
                        is_dir: md.is_dir(),
                        size: md.size.unwrap_or(0),
                        mtime: md.mtime.unwrap_or(0) as u64,
                        perms: md.permissions.unwrap_or(0) & 0o7777,
                    }
                })
                .collect();
            entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
            let _ = ev.send(SftpEvent::Listing { path: path.to_string(), entries });
        }
        Err(e) => {
            let _ = ev.send(SftpEvent::Error(format!("列目录失败: {e}")));
        }
    }
}

async fn download(
    sftp: &russh_sftp::client::SftpSession,
    remote: &str,
    local: &std::path::Path,
    ev: &crossbeam_channel::Sender<SftpEvent>,
) -> Result<(), BoxErr> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let total = sftp.metadata(remote).await.ok().and_then(|m| m.size).unwrap_or(0);
    let mut rf = sftp.open(remote).await?;
    let mut lf = tokio::fs::File::create(local).await?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = rf.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        lf.write_all(&buf[..n]).await?;
        done += n as u64;
        let _ = ev.send(SftpEvent::Progress { done, total });
    }
    lf.flush().await?;
    Ok(())
}

async fn upload(
    sftp: &russh_sftp::client::SftpSession,
    local: &std::path::Path,
    remote: &str,
    ev: &crossbeam_channel::Sender<SftpEvent>,
) -> Result<(), BoxErr> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let total = tokio::fs::metadata(local).await.map(|m| m.len()).unwrap_or(0);
    let mut lf = tokio::fs::File::open(local).await?;
    let mut rf = sftp.create(remote).await?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = lf.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        rf.write_all(&buf[..n]).await?;
        done += n as u64;
        let _ = ev.send(SftpEvent::Progress { done, total });
    }
    rf.flush().await?;
    rf.shutdown().await?;
    Ok(())
}

/// Join a remote (POSIX) path with a child name.
fn rjoin(base: &str, name: &str) -> String {
    if base.ends_with('/') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

/// Recursively download a remote directory tree into `local`.
fn download_dir<'a>(
    sftp: &'a russh_sftp::client::SftpSession,
    remote: &'a str,
    local: &'a std::path::Path,
    ev: &'a crossbeam_channel::Sender<SftpEvent>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), BoxErr>> + Send + 'a>> {
    Box::pin(async move {
        tokio::fs::create_dir_all(local).await?;
        for entry in sftp.read_dir(remote).await? {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let rpath = rjoin(remote, &name);
            let lpath = local.join(&name);
            if entry.metadata().is_dir() {
                download_dir(sftp, &rpath, &lpath, ev).await?;
            } else {
                download(sftp, &rpath, &lpath, ev).await?;
            }
        }
        Ok(())
    })
}

/// Recursively upload a local directory tree into `remote`.
fn upload_dir<'a>(
    sftp: &'a russh_sftp::client::SftpSession,
    local: &'a std::path::Path,
    remote: &'a str,
    ev: &'a crossbeam_channel::Sender<SftpEvent>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), BoxErr>> + Send + 'a>> {
    Box::pin(async move {
        let _ = sftp.create_dir(remote).await; // ignore "already exists"
        let mut rd = tokio::fs::read_dir(local).await?;
        while let Some(entry) = rd.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let lpath = entry.path();
            let rpath = rjoin(remote, &name);
            if entry.file_type().await?.is_dir() {
                upload_dir(sftp, &lpath, &rpath, ev).await?;
            } else {
                upload(sftp, &lpath, &rpath, ev).await?;
            }
        }
        Ok(())
    })
}

// --- Tunnels (-L local, -R remote, -D dynamic SOCKS) -----------------------

/// Which kind of forward a [`ForwardSpec`] describes.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Debug)]
pub enum ForwardKind {
    /// -L: listen on 127.0.0.1:`local_port`, tunnel to `remote_host:remote_port`.
    #[default]
    Local,
    /// -R: server listens on `local_port`, tunnels back to our `remote_host:remote_port`.
    Remote,
    /// -D: local SOCKS5 proxy on `local_port` (remote fields unused).
    Dynamic,
}

/// One port forward.
#[derive(Clone, Serialize, Deserialize)]
pub struct ForwardSpec {
    #[serde(default)]
    pub kind: ForwardKind,
    pub local_port: u16,
    #[serde(default)]
    pub remote_host: String,
    #[serde(default)]
    pub remote_port: u16,
}

/// Tunnel session -> UI.
#[derive(Debug)]
pub enum TunnelEvent {
    Listening(u16),
    Error(String),
    Closed,
}

/// Handle the UI keeps for a session's tunnels. Dropping it tears them down.
pub struct TunnelHandle {
    events: crossbeam_channel::Receiver<TunnelEvent>,
    task: tokio::task::JoinHandle<()>,
}

impl TunnelHandle {
    pub fn try_event(&self) -> Option<TunnelEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.task.abort(); // stops run_tunnels -> drops listeners -> frees ports
    }
}

/// Aborts the held tasks when dropped (used to stop acceptor loops).
struct AbortOnDrop(Vec<tokio::task::AbortHandle>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for a in &self.0 {
            a.abort();
        }
    }
}

/// Open a dedicated connection that serves `forwards` for one session.
pub fn tunnel_connect(cfg: SshConfig, forwards: Vec<ForwardSpec>) -> TunnelHandle {
    let (ev_tx, ev_rx) = crossbeam_channel::unbounded::<TunnelEvent>();
    let task = runtime().spawn(async move {
        if let Err(e) = run_tunnels(cfg, forwards, &ev_tx).await {
            let _ = ev_tx.send(TunnelEvent::Error(e.to_string()));
        }
        let _ = ev_tx.send(TunnelEvent::Closed);
    });
    TunnelHandle { events: ev_rx, task }
}

async fn run_tunnels(
    cfg: SshConfig,
    forwards: Vec<ForwardSpec>,
    ev: &crossbeam_channel::Sender<TunnelEvent>,
) -> Result<(), BoxErr> {
    let remote_forwards: Vec<ForwardSpec> = forwards
        .iter()
        .filter(|f| f.kind == ForwardKind::Remote)
        .cloned()
        .collect();

    // Shared across all acceptor/forward tasks; the last Arc dropped closes the
    // connection (and its jump-host keepalive chain). The handler services -R.
    let conn = Arc::new(
        connect_and_auth_rf(&cfg, remote_forwards.clone())
            .await
            .map_err(|e| -> BoxErr { e.into() })?,
    );
    let mut guard = AbortOnDrop(Vec::new());

    // Ask the server to open the -R listening ports.
    for f in &remote_forwards {
        match conn.handle.tcpip_forward("127.0.0.1", f.local_port as u32).await {
            Ok(_) => {
                let _ = ev.send(TunnelEvent::Listening(f.local_port));
            }
            Err(e) => {
                let _ = ev.send(TunnelEvent::Error(format!(
                    "远程端口 {} 转发请求失败: {e}",
                    f.local_port
                )));
            }
        }
    }

    // Local (-L) and dynamic SOCKS (-D) forwards listen on our side.
    for f in forwards.into_iter().filter(|f| f.kind != ForwardKind::Remote) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", f.local_port))
            .await
            .map_err(|e| -> BoxErr { format!("绑定本地端口 {} 失败: {e}", f.local_port).into() })?;
        let _ = ev.send(TunnelEvent::Listening(f.local_port));
        let conn = conn.clone();
        let ev = ev.clone();
        let jh = runtime().spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((sock, _)) => {
                        let conn = conn.clone();
                        let f = f.clone();
                        let ev = ev.clone();
                        runtime().spawn(async move {
                            let r = if f.kind == ForwardKind::Dynamic {
                                forward_dynamic(&conn, sock).await
                            } else {
                                forward_one(&conn, &f, sock).await
                            };
                            if let Err(e) = r {
                                let _ = ev.send(TunnelEvent::Error(format!(
                                    "本地 {} 转发出错: {e}",
                                    f.local_port
                                )));
                            }
                        });
                    }
                    Err(_) => break,
                }
            }
        });
        guard.0.push(jh.abort_handle());
    }

    // Hold the connection + acceptor guard until this task is aborted (on Drop
    // of the TunnelHandle), which frees every listener.
    let _conn = conn;
    std::future::pending::<()>().await;
    drop(guard);
    Ok(())
}

/// -L: splice a local connection to a fixed remote target over the SSH channel.
async fn forward_one(
    conn: &Connected,
    f: &ForwardSpec,
    mut sock: tokio::net::TcpStream,
) -> Result<(), BoxErr> {
    let chan = conn
        .handle
        .channel_open_direct_tcpip(f.remote_host.clone(), f.remote_port as u32, "127.0.0.1", 0)
        .await?;
    let mut stream = chan.into_stream();
    tokio::io::copy_bidirectional(&mut sock, &mut stream).await?;
    Ok(())
}

/// -D: perform a minimal SOCKS5 handshake, then tunnel to the requested target.
async fn forward_dynamic(
    conn: &Connected,
    mut sock: tokio::net::TcpStream,
) -> Result<(), BoxErr> {
    let (host, port) = socks5_handshake(&mut sock).await?;
    let chan = conn
        .handle
        .channel_open_direct_tcpip(host, port as u32, "127.0.0.1", 0)
        .await?;
    let mut stream = chan.into_stream();
    tokio::io::copy_bidirectional(&mut sock, &mut stream).await?;
    Ok(())
}

/// Minimal SOCKS5 server side: no-auth greeting + CONNECT, returns (host, port).
async fn socks5_handshake(sock: &mut tokio::net::TcpStream) -> Result<(String, u16), BoxErr> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // Greeting: VER, NMETHODS, METHODS...
    let ver = sock.read_u8().await?;
    if ver != 0x05 {
        return Err("仅支持 SOCKS5".into());
    }
    let nmethods = sock.read_u8().await? as usize;
    let mut methods = vec![0u8; nmethods];
    sock.read_exact(&mut methods).await?;
    sock.write_all(&[0x05, 0x00]).await?; // choose no-auth

    // Request: VER, CMD, RSV, ATYP, ADDR, PORT
    let mut head = [0u8; 4];
    sock.read_exact(&mut head).await?;
    if head[0] != 0x05 {
        return Err("SOCKS5 请求格式错误".into());
    }
    if head[1] != 0x01 {
        // Only CONNECT is supported; reply "command not supported".
        let _ = sock
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return Err("仅支持 CONNECT".into());
    }
    let host = match head[3] {
        0x01 => {
            let mut a = [0u8; 4];
            sock.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        0x03 => {
            let len = sock.read_u8().await? as usize;
            let mut d = vec![0u8; len];
            sock.read_exact(&mut d).await?;
            String::from_utf8_lossy(&d).into_owned()
        }
        0x04 => {
            let mut a = [0u8; 16];
            sock.read_exact(&mut a).await?;
            std::net::Ipv6Addr::from(a).to_string()
        }
        _ => return Err("不支持的地址类型".into()),
    };
    let port = sock.read_u16().await?;
    // Success reply with a dummy bound address.
    sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zmodem_start_is_detected() {
        assert!(is_zmodem_start(b"rz waiting to receive.\r\n**\x18B0000"));
        assert!(!is_zmodem_start(b"totally normal shell output"));
    }

    #[test]
    fn proxyjump_parses_user_host_port() {
        let mut s = SavedSession::new_basic("x".into(), "h".into(), 22, String::new(), "g");
        parse_proxyjump("bob@jump.example:2222", &mut s);
        assert_eq!(s.jump_user, "bob");
        assert_eq!(s.jump_host, "jump.example");
        assert_eq!(s.jump_port, 2222);
    }

    #[test]
    fn proxyjump_defaults_port_and_user() {
        let mut s = SavedSession::new_basic("x".into(), "h".into(), 22, String::new(), "g");
        parse_proxyjump("jump.example", &mut s);
        assert_eq!(s.jump_host, "jump.example");
        assert_eq!(s.jump_port, 22);
        assert!(s.jump_user.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn putty_name_is_percent_decoded() {
        assert_eq!(putty_decode("my%20server"), "my server");
        assert_eq!(putty_decode("plain"), "plain");
    }
}
