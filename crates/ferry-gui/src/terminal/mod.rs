//! SSH terminal tab: saved sessions + a "new session" form (password or key),
//! multiple concurrent sessions as tabs, each a classic VT terminal rendered
//! from a `vt100` parser fed by `ferry_core::ssh`.

use crate::ai;
use eframe::egui;
use egui::Color32;
use ferry_core::ssh::{
    self, AuthKind, ForwardKind, ForwardSpec, SavedSession, SftpEntry, SftpEvent, SftpHandle,
    Snippet, SshAuth, SshConfig, SshEvent, SshHandle, Trigger, TunnelEvent, TunnelHandle,
};

mod helpers;
use helpers::*;
mod ai_agent;
mod safety;
mod sessions;
mod spec;
mod sftp;
mod blocks;
mod windows;

const FONT_SIZE: f32 = 14.0;
const SEL: Color32 = Color32::from_rgba_premultiplied(70, 100, 170, 110);
const SEARCH_HL: Color32 = Color32::from_rgba_premultiplied(150, 110, 20, 120);

/// An AI provider preset: API shape, base URL, and a few model presets.
struct AiProvider {
    id: &'static str,
    name: &'static str,
    base: &'static str,
    /// true → OpenAI-compatible `/chat/completions`; false → Anthropic `/v1/messages`.
    openai: bool,
    models: &'static [(&'static str, &'static str)],
}

/// Built-in providers. The OpenAI-compatible ones cover most vendors; pick
/// 自定义 for anything else (just set base URL + model).
const PROVIDERS: &[AiProvider] = &[
    AiProvider {
        id: "anthropic",
        name: "Anthropic (Claude)",
        base: "https://api.anthropic.com",
        openai: false,
        models: &[
            ("claude-haiku-4-5-20251001", "Haiku 4.5（快·省）"),
            ("claude-sonnet-4-6", "Sonnet 4.6（均衡）"),
            ("claude-opus-4-8", "Opus 4.8（最强）"),
        ],
    },
    AiProvider {
        id: "openai",
        name: "OpenAI (GPT)",
        base: "https://api.openai.com/v1",
        openai: true,
        models: &[
            ("gpt-4o-mini", "GPT-4o mini（快·省）"),
            ("gpt-4o", "GPT-4o"),
            ("gpt-4.1", "GPT-4.1"),
            ("o4-mini", "o4-mini（推理）"),
        ],
    },
    AiProvider {
        id: "deepseek",
        name: "DeepSeek 深度求索",
        base: "https://api.deepseek.com",
        openai: true,
        models: &[
            ("deepseek-chat", "DeepSeek-V3（对话）"),
            ("deepseek-reasoner", "DeepSeek-R1（推理）"),
        ],
    },
    AiProvider {
        id: "moonshot",
        name: "Moonshot 月之暗面 (Kimi)",
        base: "https://api.moonshot.cn/v1",
        openai: true,
        models: &[
            ("moonshot-v1-8k", "Kimi 8k"),
            ("moonshot-v1-32k", "Kimi 32k"),
            ("moonshot-v1-128k", "Kimi 128k"),
        ],
    },
    AiProvider {
        id: "zhipu",
        name: "智谱 GLM",
        base: "https://open.bigmodel.cn/api/paas/v4",
        openai: true,
        models: &[
            ("glm-4-flash", "GLM-4-Flash（快·免费）"),
            ("glm-4-air", "GLM-4-Air"),
            ("glm-4-plus", "GLM-4-Plus"),
        ],
    },
    AiProvider {
        id: "qwen",
        name: "通义千问 Qwen",
        base: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        openai: true,
        models: &[
            ("qwen-turbo", "Qwen Turbo（快·省）"),
            ("qwen-plus", "Qwen Plus"),
            ("qwen-max", "Qwen Max"),
        ],
    },
    AiProvider {
        id: "gemini",
        name: "Google Gemini",
        base: "https://generativelanguage.googleapis.com/v1beta/openai",
        openai: true,
        models: &[
            ("gemini-2.0-flash", "Gemini 2.0 Flash"),
            ("gemini-1.5-flash", "Gemini 1.5 Flash"),
            ("gemini-1.5-pro", "Gemini 1.5 Pro"),
        ],
    },
    AiProvider {
        id: "openrouter",
        name: "OpenRouter（聚合）",
        base: "https://openrouter.ai/api/v1",
        openai: true,
        models: &[
            ("openai/gpt-4o-mini", "GPT-4o mini"),
            ("anthropic/claude-3.5-sonnet", "Claude 3.5 Sonnet"),
            ("deepseek/deepseek-chat", "DeepSeek Chat"),
        ],
    },
    AiProvider {
        id: "ollama",
        name: "Ollama（本地）",
        base: "http://localhost:11434/v1",
        openai: true,
        models: &[
            ("llama3.1", "Llama 3.1"),
            ("qwen2.5", "Qwen2.5"),
            ("mistral", "Mistral"),
        ],
    },
    AiProvider {
        id: "custom",
        name: "自定义（OpenAI 兼容）",
        base: "",
        openai: true,
        models: &[],
    },
];

fn ai_model_label(prov: usize, id: &str) -> String {
    PROVIDERS
        .get(prov)
        .and_then(|p| p.models.iter().find(|(m, _)| *m == id))
        .map(|(_, l)| l.to_string())
        .unwrap_or_else(|| {
            if id.trim().is_empty() {
                "（填自定义 ID）".to_string()
            } else {
                format!("自定义: {id}")
            }
        })
}

/// Build an xterm mouse report (SGR 1006 or legacy X10) for the given cell.
fn mouse_seq(
    enc: vt100::MouseProtocolEncoding,
    btn: u8,
    col0: u16,
    row0: u16,
    pressed: bool,
    motion: bool,
) -> Vec<u8> {
    let mut b = btn;
    if motion {
        b += 32;
    }
    let col = col0.saturating_add(1);
    let row = row0.saturating_add(1);
    match enc {
        vt100::MouseProtocolEncoding::Sgr => {
            format!("\x1b[<{};{};{}{}", b, col, row, if pressed { 'M' } else { 'm' }).into_bytes()
        }
        _ => vec![
            0x1b,
            b'[',
            b'M',
            32u8.saturating_add(if pressed { b } else { 3 }),
            32u8.saturating_add(col.min(223) as u8),
            32u8.saturating_add(row.min(223) as u8),
        ],
    }
}

/// Render a notebook's markdown with runnable cells. `$ cmd` lines and fenced
/// ``` code blocks get a ▶ button; clicking sets `to_send` to the command.
fn render_notebook(ui: &mut egui::Ui, text: &str, to_send: &mut Option<String>) {
    let mut in_code = false;
    let mut code_buf: Vec<String> = Vec::new();
    let mut block_no = 0usize;
    for (li, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.trim_start().starts_with("```") {
            if in_code {
                // Close: render the accumulated code block with a run button.
                let cmd = code_buf.join("\n");
                let body = cmd.clone();
                ui.push_id(("nb_code", block_no), |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("▶ 运行").clicked() && !body.trim().is_empty() {
                                *to_send = Some(body.clone());
                            }
                            ui.label(
                                egui::RichText::new("代码块")
                                    .color(Color32::GRAY)
                                    .size(11.0),
                            );
                        });
                        ui.add(
                            egui::Label::new(egui::RichText::new(&body).monospace())
                                .wrap(),
                        );
                    });
                });
                block_no += 1;
                code_buf.clear();
                in_code = false;
            } else {
                in_code = true;
                code_buf.clear();
            }
            continue;
        }
        if in_code {
            code_buf.push(line.to_string());
            continue;
        }
        let trimmed = line.trim_start();
        if let Some(h) = trimmed.strip_prefix("## ") {
            ui.add_space(2.0);
            ui.label(egui::RichText::new(h).strong().size(15.0));
        } else if let Some(h) = trimmed.strip_prefix("# ") {
            ui.add_space(3.0);
            ui.label(egui::RichText::new(h).strong().size(18.0));
        } else if let Some(cmd) = trimmed.strip_prefix("$ ") {
            let cmd = cmd.to_string();
            ui.push_id(("nb_cmd", li), |ui| {
                ui.horizontal(|ui| {
                    if ui.button("▶").on_hover_text("发送到当前标签").clicked()
                        && !cmd.trim().is_empty()
                    {
                        *to_send = Some(cmd.clone());
                    }
                    ui.label(egui::RichText::new(&cmd).monospace());
                });
            });
        } else if trimmed.is_empty() {
            ui.add_space(4.0);
        } else {
            ui.label(egui::RichText::new(line));
        }
    }
    // Unterminated final code block: still show it as runnable.
    if in_code && !code_buf.is_empty() {
        let body = code_buf.join("\n");
        ui.push_id(("nb_code", block_no), |ui| {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                if ui.button("▶ 运行").clicked() && !body.trim().is_empty() {
                    *to_send = Some(body.clone());
                }
                ui.add(egui::Label::new(egui::RichText::new(&body).monospace()).wrap());
            });
        });
    }
}

/// Build a syntax-highlighted LayoutJob for the command input editor:
/// command word, `-flags`, "quoted strings" and brackets get distinct colors.
fn highlight_cmd(text: &str, font_size: f32, fg: Color32) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let font = egui::FontId::monospace(font_size);
    let cmd_col = Color32::from_rgb(120, 210, 140);
    let flag_col = Color32::from_rgb(110, 180, 235);
    let str_col = Color32::from_rgb(220, 180, 90);
    let brk_col = Color32::from_rgb(200, 150, 220);
    let mut job = LayoutJob::default();
    let fmt = |c: Color32| TextFormat {
        font_id: font.clone(),
        color: c,
        ..Default::default()
    };
    let flush = |job: &mut LayoutJob, word: &mut String, is_first: bool| {
        if !word.is_empty() {
            let col = if word.starts_with('-') {
                flag_col
            } else if is_first {
                cmd_col
            } else {
                fg
            };
            job.append(word, 0.0, fmt(col));
            word.clear();
        }
    };
    let mut word = String::new();
    let mut command_done = false;
    let mut it = text.chars().peekable();
    while let Some(ch) = it.next() {
        if ch == '"' || ch == '\'' {
            let is_cmd = !command_done && !word.is_empty();
            flush(&mut job, &mut word, is_cmd);
            if is_cmd {
                command_done = true;
            }
            let mut s = String::new();
            s.push(ch);
            while let Some(&c2) = it.peek() {
                it.next();
                s.push(c2);
                if c2 == ch {
                    break;
                }
            }
            job.append(&s, 0.0, fmt(str_col));
        } else if matches!(ch, '(' | ')' | '{' | '}' | '[' | ']') {
            let is_cmd = !command_done && !word.is_empty();
            flush(&mut job, &mut word, is_cmd);
            if is_cmd {
                command_done = true;
            }
            job.append(&ch.to_string(), 0.0, fmt(brk_col));
        } else if ch.is_whitespace() {
            let is_cmd = !command_done && !word.is_empty();
            flush(&mut job, &mut word, is_cmd);
            if is_cmd {
                command_done = true;
            }
            job.append(&ch.to_string(), 0.0, fmt(fg));
        } else {
            word.push(ch);
        }
    }
    let is_cmd = !command_done && !word.is_empty();
    flush(&mut job, &mut word, is_cmd);
    job
}

/// Common commands offered by the completion menu when typing the first word.
const COMMON_CMDS: &[&str] = &[
    "ls", "cd", "cat", "grep", "find", "ps", "kill", "top", "htop", "df", "du", "tar", "gzip",
    "gunzip", "curl", "wget", "ssh", "scp", "rsync", "vim", "nano", "less", "more", "head", "tail",
    "chmod", "chown", "mkdir", "rmdir", "rm", "cp", "mv", "touch", "echo", "export", "source",
    "sudo", "apt", "apt-get", "yum", "dnf", "pacman", "systemctl", "service", "journalctl",
    "docker", "docker-compose", "kubectl", "git", "make", "cargo", "npm", "node", "python",
    "python3", "pip", "pip3", "go", "java", "mvn", "awk", "sed", "sort", "uniq", "wc", "xargs",
    "tmux", "screen", "ping", "netstat", "ss", "ip", "ifconfig", "mount", "umount", "free", "uname",
    "whoami", "which", "man", "history", "clear", "exit", "pwd", "ll", "watch", "nohup",
];

/// Compute completion candidates for the current input stem: history + common
/// commands when typing the first word, or subcommands of known tools after it.
fn completions(stem: &str, history: &[String], remote: &[String]) -> Vec<String> {
    let stem = stem.trim_start();
    if stem.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let add = |s: String, out: &mut Vec<String>| {
        if s.as_str() != stem && !out.contains(&s) {
            out.push(s);
        }
    };
    // Build the candidate pool: history (full lines) always; then either known
    // subcommands (2nd token) or first-word commands ($PATH + common).
    let mut pool: Vec<String> = Vec::new();
    for h in history.iter().rev() {
        pool.push(h.clone());
    }
    if let Some(sp) = stem.find(' ') {
        let (head, rest) = stem.split_at(sp);
        let rest = rest.trim_start();
        if !rest.contains(' ') {
            for (s, _desc) in spec::subcommands(head) {
                pool.push(format!("{head} {s}"));
            }
        }
    } else {
        for c in COMMON_CMDS {
            pool.push(c.to_string());
        }
        for c in remote {
            pool.push(c.clone());
        }
    }
    // Pass 1: prefix matches (these support gray ghost-text — candidate extends
    // the typed stem). Pass 2: fuzzy subsequence matches (≥2 chars, to avoid noise).
    for c in &pool {
        if c.starts_with(stem) {
            add(c.clone(), &mut out);
        }
    }
    if stem.chars().count() >= 2 {
        for c in &pool {
            if !c.starts_with(stem) && fuzzy_match(c, stem) {
                add(c.clone(), &mut out);
            }
        }
    }
    out.truncate(40);
    out
}

/// Case-insensitive subsequence test: is every char of `needle` found in order
/// somewhere in `hay`? (e.g. "gco" matches "git checkout").
fn fuzzy_match(hay: &str, needle: &str) -> bool {
    let mut h = hay.chars().flat_map(|c| c.to_lowercase());
    'outer: for nc in needle.chars().flat_map(|c| c.to_lowercase()) {
        for hc in h.by_ref() {
            if hc == nc {
                continue 'outer;
            }
        }
        return false;
    }
    true
}

/// Commands whose arguments are file/path-like (get automatic path completion).
/// Excludes subcommand-style tools (git/docker/…) so their 1st arg stays a subcmd.
const PATH_CMDS: &[&str] = &[
    "cd", "ls", "ll", "la", "l", "cat", "bat", "tac", "less", "more", "head", "tail", "vi", "vim",
    "nvim", "nano", "emacs", "gedit", "rm", "cp", "mv", "touch", "mkdir", "rmdir", "chmod", "chown",
    "chgrp", "ln", "stat", "file", "du", "tree", "realpath", "readlink", "source", ".", "tar",
    "gzip", "gunzip", "bzip2", "xz", "zip", "unzip", "rsync", "find", "grep", "egrep", "fgrep",
    "rg", "ag", "wc", "sort", "uniq", "cut", "sed", "awk", "diff", "cmp", "patch", "dd", "md5sum",
    "sha1sum", "sha256sum", "python", "python3", "node", "ruby", "perl", "bash", "sh", "zsh",
    "java", "open", "xdg-open", "code", "subl", "scp", "install", "mount", "umount", "df", "./",
];

/// Heuristic: does the token already look like a filesystem path?
fn looks_like_path(s: &str) -> bool {
    s.starts_with('/')
        || s.starts_with("./")
        || s.starts_with("../")
        || s.starts_with('~')
        || s.contains('/')
}

/// dynamic (remote-queried) completions for the argument being typed.
/// Returns (ready candidates from cache, optional (cache-key, query-command) to
/// run remotely if not yet cached). Covers filesystem paths plus git branches /
/// docker containers / systemctl units.
fn dynamic_completions(
    stem: &str,
    cache: &std::collections::HashMap<String, Vec<String>>,
    cwd: &str,
) -> (Vec<String>, Option<(String, String)>) {
    let mut out = Vec::new();
    // Need an argument (something after the command + a space).
    let Some(sp) = stem.find(' ') else {
        return (out, None);
    };
    let head = &stem[..sp];
    let last_ws = stem.rfind(|c: char| c.is_whitespace()).unwrap();
    let prefix = &stem[..last_ws + 1]; // command + args up to (incl.) the last space
    let last = &stem[last_ws + 1..]; // the token being completed
    let tokens: Vec<&str> = stem.split_whitespace().collect();
    let sub = tokens.get(1).copied().unwrap_or("");

    // Helper to collect cached values whose name extends `last`.
    let collect = |key: &str, out: &mut Vec<String>| {
        if let Some(vals) = cache.get(key) {
            for v in vals {
                if v.starts_with(last) {
                    out.push(format!("{prefix}{v}"));
                }
            }
        }
    };

    // git branch arguments.
    if head == "git"
        && matches!(
            sub,
            "checkout" | "switch" | "merge" | "rebase" | "branch" | "log" | "diff" | "cherry-pick"
                | "reset"
        )
        && tokens.len() >= 2
    {
        let key = format!("gitbr:{cwd}");
        collect(&key, &mut out);
        let cmd = "git branch --all --format='%(refname:short)' 2>/dev/null".to_string();
        return (out, Some((key, cmd)));
    }
    // docker container names.
    if head == "docker"
        && matches!(
            sub,
            "exec" | "stop" | "start" | "restart" | "logs" | "rm" | "inspect" | "attach" | "top"
                | "kill" | "pause" | "unpause"
        )
    {
        let key = "dockerps".to_string();
        collect(&key, &mut out);
        let cmd = "docker ps -a --format '{{.Names}}' 2>/dev/null".to_string();
        return (out, Some((key, cmd)));
    }
    // systemctl unit names.
    if head == "systemctl"
        && matches!(
            sub,
            "start" | "stop" | "restart" | "status" | "enable" | "disable" | "reload" | "cat"
                | "show" | "is-active" | "is-enabled"
        )
    {
        let key = "systemd".to_string();
        collect(&key, &mut out);
        let cmd =
            "systemctl list-unit-files --no-legend --no-pager 2>/dev/null|awk '{print $1}'"
                .to_string();
        return (out, Some((key, cmd)));
    }
    // kubectl pod names.
    if head == "kubectl"
        && matches!(
            sub,
            "logs" | "exec" | "describe" | "delete" | "port-forward" | "edit"
        )
    {
        let key = "kubepods".to_string();
        collect(&key, &mut out);
        let cmd =
            "kubectl get pods --no-headers -o custom-columns=:metadata.name 2>/dev/null".to_string();
        return (out, Some((key, cmd)));
    }
    // make targets (Makefile in the cwd).
    if head == "make" && prefix.trim() == head {
        let key = format!("make:{cwd}");
        collect(&key, &mut out);
        let cmd =
            "grep -hoE '^[a-zA-Z0-9_.-]+:' Makefile GNUmakefile makefile 2>/dev/null|sed 's/:.*//'|sort -u"
                .to_string();
        return (out, Some((key, cmd)));
    }
    // npm run scripts (from package.json in the cwd).
    if head == "npm" && sub == "run" {
        let key = format!("npm:{cwd}");
        collect(&key, &mut out);
        let cmd = "node -e 'try{process.stdout.write(Object.keys((require(\"./package.json\").scripts)||{}).join(\"\\n\"))}catch(e){}' 2>/dev/null".to_string();
        return (out, Some((key, cmd)));
    }
    // ssh / scp / sftp / mosh known hosts (first argument only).
    if matches!(head, "ssh" | "scp" | "sftp" | "mosh") && prefix.trim() == head && !last.contains('@')
    {
        let key = "sshhosts".to_string();
        collect(&key, &mut out);
        let cmd = "{ grep -iE '^[[:space:]]*Host[[:space:]]' ~/.ssh/config 2>/dev/null|awk '{for(i=2;i<=NF;i++)print $i}'; cut -d' ' -f1 ~/.ssh/known_hosts 2>/dev/null|tr ',' '\\n'|sed 's/\\[//g;s/\\]:.*//'; }|grep -vE '[*?]'|sort -u".to_string();
        return (out, Some((key, cmd)));
    }
    // pkill / killall process names (first argument only).
    if matches!(head, "pkill" | "killall") && prefix.trim() == head {
        let key = "procs".to_string();
        collect(&key, &mut out);
        let cmd = "ps -eo comm= 2>/dev/null|sort -u".to_string();
        return (out, Some((key, cmd)));
    }
    // Flag completion (current token starts with '-') — only for curated safe
    // tools (COMMON_CMDS), running just `<cmd> --help` so user scripts aren't run.
    if last.starts_with('-') && COMMON_CMDS.contains(&head) {
        // Instant, described flags from the spec registry, then dynamic --help flags.
        for (f, _d) in spec::flags(head) {
            if f.starts_with(last) {
                let cand = format!("{prefix}{f}");
                if !out.contains(&cand) {
                    out.push(cand);
                }
            }
        }
        let key = format!("flag:{head}");
        collect(&key, &mut out);
        let cmd = format!(
            "{head} --help </dev/null 2>&1|grep -oE -- '--?[A-Za-z0-9][A-Za-z0-9-]*'|sort -u|head -300"
        );
        return (out, Some((key, cmd)));
    }

    // Default: filesystem path completion — ONLY for commands that take file/path
    // arguments (PATH_CMDS), or when the token already looks like a path. So
    // `git `/`kk `/`docker ` don't dump the directory, but `cd `/`cat fo`/`vim /e` do.
    if !(PATH_CMDS.contains(&head) || looks_like_path(last)) {
        return (out, None);
    }
    let (dir_part, base) = match last.rfind('/') {
        Some(p) => (&last[..p + 1], &last[p + 1..]),
        None => ("", last),
    };
    let ls_dir = if dir_part.is_empty() {
        ".".to_string()
    } else {
        let d = dir_part.trim_end_matches('/');
        if d.is_empty() { "/".to_string() } else { d.to_string() }
    };
    let key = format!("path:{cwd}|{ls_dir}");
    if let Some(vals) = cache.get(&key) {
        for name in vals {
            if name.starts_with(base) && name.as_str() != "./" && name.as_str() != "../" {
                out.push(format!("{prefix}{dir_part}{name}"));
            }
        }
    }
    let q = ls_dir.replace('\'', "'\\''");
    let cmd = format!("ls -1ap -- '{q}' 2>/dev/null");
    (out, Some((key, cmd)))
}

/// Extract unique `{{name}}` placeholders from a snippet template, in order.
fn parse_params(t: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = t;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        if let Some(close) = after.find("}}") {
            let name = after[..close].trim().to_string();
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
            rest = &after[close + 2..];
        } else {
            break;
        }
    }
    out
}

/// Replace `{{name}}` placeholders with the provided values.
fn substitute_params(tmpl: &str, params: &[(String, String)]) -> String {
    let mut s = tmpl.to_string();
    for (name, val) in params {
        let pat = ["{{", name.as_str(), "}}"].concat();
        s = s.replace(&pat, val);
    }
    s
}

/// Format a millisecond duration compactly ("820ms" / "3.4s").
fn fmt_dur(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b < 0xE0 {
        2
    } else if b < 0xF0 {
        3
    } else {
        4
    }
}

/// Update the current foreground color from an SGR parameter list (`ESC[..m`).
fn apply_sgr(params: &str, fg: &mut Color32, base: Color32, theme: &Theme) {
    if params.is_empty() {
        *fg = base;
        return;
    }
    let mut it = params.split(';');
    while let Some(p) = it.next() {
        match p {
            "" | "0" | "39" => *fg = base,
            "38" => match it.next() {
                Some("5") => {
                    if let Some(n) = it.next().and_then(|x| x.parse::<u8>().ok()) {
                        *fg = palette(n, theme);
                    }
                }
                Some("2") => {
                    let r = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                    let g = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                    let b = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                    *fg = Color32::from_rgb(r, g, b);
                }
                _ => {}
            },
            _ => {
                if let Ok(code) = p.parse::<u8>() {
                    if (30..=37).contains(&code) {
                        *fg = palette(code - 30, theme);
                    } else if (90..=97).contains(&code) {
                        *fg = palette(code - 90 + 8, theme);
                    }
                }
            }
        }
    }
}

/// Turn output containing SGR color escapes into a colored egui layout job.
fn sgr_to_job(s: &str, base: Color32, theme: &Theme, size: f32) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let font = egui::FontId::monospace(size);
    let mut job = LayoutJob::default();
    let mut fg = base;
    let b = s.as_bytes();
    let n = b.len();
    let (mut i, mut seg) = (0usize, 0usize);
    let flush = |job: &mut LayoutJob, text: &str, fg: Color32| {
        if !text.is_empty() {
            job.append(
                text,
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color: fg,
                    ..Default::default()
                },
            );
        }
    };
    while i < n {
        if b[i] == 0x1b && i + 1 < n && b[i + 1] == b'[' {
            flush(&mut job, &s[seg..i], fg);
            let mut j = i + 2;
            while j < n && !(0x40..=0x7e).contains(&b[j]) {
                j += 1;
            }
            if j >= n {
                seg = n;
                break;
            }
            if b[j] == b'm' {
                apply_sgr(&s[i + 2..j], &mut fg, base, theme);
            }
            i = j + 1;
            seg = i;
        } else if b[i] == 0x1b {
            flush(&mut job, &s[seg..i], fg);
            i = (i + 2).min(n);
            seg = i;
        } else {
            i += utf8_len(b[i]);
        }
    }
    flush(&mut job, &s[seg.min(n)..], fg);
    job
}

/// Resolve carriage-return overwrites per line so progress bars show their final
/// state instead of every intermediate write (ANSI was already stripped at capture).
fn render_output(raw: &str) -> String {
    raw.split('\n')
        .map(|line| line.rsplit('\r').find(|s| !s.is_empty()).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Keep the last `max` chars of `s` (char-boundary safe), prefixing "…" if cut.
fn tail_chars(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

/// One-time shell snippet (bash/zsh) installing shell integration: OSC 7 for the
/// cwd (SFTP follow) and OSC 133 semantic prompt marks (A/B/C/D;exit) for command
/// blocks. Injected once per connection; leading Ctrl-U clears any half-typed line.
const SHELL_INTEGRATION: &str = "\x15__ferry_osc(){ printf '\\033]7;file://%s%s\\a' \"${HOSTNAME:-$HOST}\" \"$PWD\"; }; if [ -n \"$ZSH_VERSION\" ]; then __ferry_precmd(){ printf '\\033]133;D;%s\\a' \"$?\"; __ferry_osc; printf '\\033]133;A\\a'; }; __ferry_preexec(){ printf '\\033]133;C\\a'; }; typeset -ga precmd_functions preexec_functions; precmd_functions+=(__ferry_precmd); preexec_functions+=(__ferry_preexec); PS1=\"$PS1\"$'%{\\033]133;B\\a%}'; else __ferry_pc(){ local ec=$?; printf '\\033]133;D;%s\\a' \"$ec\"; __ferry_osc; printf '\\033]133;A\\a'; }; PROMPT_COMMAND=\"__ferry_pc${PROMPT_COMMAND:+;$PROMPT_COMMAND}\"; PS1=\"$PS1\"'\\[\\e]133;B\\a\\]'; PS0='\\e]133;C\\a'\"$PS0\"; fi; __ferry_osc\n";

/// PowerShell shell integration: OSC 133 marks via the prompt function (A/B/D;exit)
/// + a PSConsoleHostReadLine override (C). Enables command blocks / agent locally.
/// NOTE: no leading Ctrl-U here — PSReadLine treats a written chunk as a *paste*,
/// so a 0x15 byte lands as a literal char and breaks the line (unlike bash/zsh).
const POWERSHELL_INTEGRATION: &str = "$gp=$function:prompt; function global:prompt { $e=$LASTEXITCODE; if($null -eq $e){$e=0}; \"$([char]27)]133;D;$e$([char]7)$([char]27)]133;A$([char]7)$(& $gp)$([char]27)]133;B$([char]7)\" }; $grl=$function:PSConsoleHostReadLine; if($grl){ function global:PSConsoleHostReadLine { $x=& $grl; [Console]::Write(\"$([char]27)]133;C$([char]7)\"); $x } }\r";

/// Pick the OSC 133 / OSC 7 integration snippet for a session's shell, if any.
/// SSH assumes bash/zsh; local picks by program (cmd has no hooks → None).
fn integration_snippet(s: &Session) -> Option<&'static str> {
    if !s.local {
        return Some(SHELL_INTEGRATION);
    }
    let p = s.program.to_lowercase();
    if p.contains("powershell") || p.contains("pwsh") {
        Some(POWERSHELL_INTEGRATION)
    } else if p.contains("wsl") || p.contains("bash") || p.contains("zsh") || p.ends_with("sh") {
        Some(SHELL_INTEGRATION)
    } else {
        None // cmd.exe and friends: no prompt hooks for command blocks
    }
}

struct Theme {
    name: &'static str,
    bg: Color32,
    fg: Color32,
    ansi: [Color32; 16],
}

const fn c(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

static THEMES: &[Theme] = &[
    Theme {
        name: "深色",
        bg: c(24, 24, 28),
        fg: c(220, 220, 224),
        ansi: [
            c(0, 0, 0), c(205, 49, 49), c(13, 188, 121), c(229, 229, 16),
            c(36, 114, 200), c(188, 63, 188), c(17, 168, 205), c(229, 229, 229),
            c(102, 102, 102), c(241, 76, 76), c(35, 209, 139), c(245, 245, 67),
            c(59, 142, 234), c(214, 112, 214), c(41, 184, 219), c(255, 255, 255),
        ],
    },
    Theme {
        name: "Dracula",
        bg: c(40, 42, 54),
        fg: c(248, 248, 242),
        ansi: [
            c(33, 34, 44), c(255, 85, 85), c(80, 250, 123), c(241, 250, 140),
            c(98, 114, 164), c(255, 121, 198), c(139, 233, 253), c(248, 248, 242),
            c(98, 114, 164), c(255, 110, 103), c(90, 247, 142), c(244, 249, 157),
            c(98, 114, 164), c(255, 146, 208), c(164, 243, 255), c(255, 255, 255),
        ],
    },
    Theme {
        name: "Solarized",
        bg: c(0, 43, 54),
        fg: c(131, 148, 150),
        ansi: [
            c(7, 54, 66), c(220, 50, 47), c(133, 153, 0), c(181, 137, 0),
            c(38, 139, 210), c(211, 54, 130), c(42, 161, 152), c(238, 232, 213),
            c(0, 43, 54), c(203, 75, 22), c(88, 110, 117), c(101, 123, 131),
            c(131, 148, 150), c(108, 113, 196), c(147, 161, 161), c(253, 246, 227),
        ],
    },
    Theme {
        name: "浅色",
        bg: c(250, 250, 250),
        fg: c(40, 40, 40),
        ansi: [
            c(40, 40, 40), c(197, 30, 30), c(0, 150, 80), c(180, 140, 0),
            c(30, 90, 200), c(170, 40, 170), c(0, 140, 170), c(120, 120, 120),
            c(80, 80, 80), c(220, 50, 50), c(20, 180, 100), c(210, 170, 20),
            c(50, 110, 230), c(200, 70, 200), c(20, 170, 200), c(20, 20, 20),
        ],
    },
];

/// One command + its output, delimited by OSC 133 marks (a block).
struct Block {
    command: String,
    output: String,    // ANSI-stripped (for copy / search)
    raw: String,       // with SGR escapes (for colored rendering)
    exit: Option<i32>,
    running: bool,
    collapsed: bool,
    bookmarked: bool,
    started: std::time::Instant,
    dur_ms: Option<u64>,
}

/// One live SSH session (a tab).
struct Session {
    title: String,
    config: SshConfig,
    handle: SshHandle,
    parser: vt100::Parser,
    cols: u16,
    rows: u16,
    status: String,
    connected: bool,
    scrollback: usize,
    sel: Option<((u16, u16), (u16, u16))>, // text selection (start cell, end cell)
    // Shell integration (OSC 7 cwd + OSC 133 prompt marks).
    shell_cwd: String,
    osc_buf: Vec<u8>,
    follow_last: String,
    integ_injected: bool, // whether the shell-integration snippet was sent this connection
    // Command blocks (OSC 133).
    blocks: Vec<Block>,
    block_view: bool,             // full-area block stream + input bar
    focus_block: Option<usize>,  // highlighted block for Ctrl+↑/↓ navigation
    cmd_capture: Option<String>, // command echo accumulated between B and C marks
    capturing_output: bool,      // between C and D marks
    input_line: String,          // block input bar buffer
    pw_input: String,            // masked buffer when a password prompt is detected
    cmd_history: Vec<String>,    // commands sent via the input bar (for ↑/↓)
    hist_idx: Option<usize>,     // current position when browsing history
    comp_stem: Option<String>,   // text the user typed before Tab-cycling completions
    comp_idx: usize,             // current candidate index while Tab-cycling
    // In-terminal search.
    search_open: bool,
    search_query: String,
    search_last: String,
    search_hits: Vec<usize>, // scrollback offsets of matches (descending = oldest first)
    search_pos: usize,
    // SFTP side
    sftp: Option<SftpHandle>,
    follow_cwd: bool,
    cwd: String,
    entries: Vec<SftpEntry>,
    sftp_status: String,
    sftp_progress: Option<(u64, u64)>,
    new_dir: String,
    renaming: Option<(String, String)>, // (original name, edit buffer)
    sftp_show_hidden: bool,             // show dotfiles
    sftp_sort: u8,                      // 0=name 1=size 2=time
    sftp_chmod: Option<(String, String)>, // (file name, octal mode buffer)
    sftp_edits: Vec<(std::path::PathBuf, String)>, // (local temp, remote) being edited
    // Tunnels (local port forwards, -L)
    tunnel: Option<TunnelHandle>,
    forwards: Vec<ForwardSpec>,
    tunnel_ports: Vec<u16>,
    tunnel_status: String,
    // Session output recording (raw bytes, typescript-style).
    log: Option<std::fs::File>,
    log_path: String,
    // Auto-reconnect on unexpected drop.
    auto_reconnect: bool,
    exited_clean: bool,
    reconnect_at: Option<std::time::Instant>,
    reconnect_tries: u32,
    // Local shell (cmd/PowerShell/WSL) instead of SSH.
    local: bool,
    program: String,
    // Force shell-integration injection (set by the AI agent to read blocks).
    force_integ: bool,
    // Commands to run after (re)connect; sent once per connection.
    on_connect: String,
    on_connect_sent: bool,
    // Line buffer (ANSI-stripped) for output triggers.
    trig_buf: String,
    // Remote commands discovered from $PATH (for Tab completion).
    remote_cmds: Vec<String>,
    remote_cmds_loaded: bool,
    // Dynamic completion cache (key → raw candidate values) + in-flight keys.
    dyn_cache: std::collections::HashMap<String, Vec<String>>,
    dyn_pending: std::collections::HashSet<String>,
    // Inline images (sixel) received from the stream.
    images: Vec<DecodedImage>,
    sixel_active: bool, // currently inside a DCS (ESC P … ST)
    sixel_esc: bool,    // last byte was ESC (for DCS start/end detection)
    sixel_buf: Vec<u8>, // accumulating DCS body
}

/// A decoded inline image (from a sixel sequence). The egui texture is created
/// lazily on first render (where a `Context` is available).
struct DecodedImage {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
    tex: Option<egui::TextureHandle>,
}

/// The "new session" form.
struct Form {
    name: String,
    group: String,
    host: String,
    port: String,
    user: String,
    auth: AuthKind,
    password: String,
    key_path: String,
    passphrase: String,
    save_secret: bool,
    // ProxyJump
    jump_enabled: bool,
    jump_host: String,
    jump_port: String,
    jump_user: String,
    jump_auth: AuthKind,
    jump_password: String,
    jump_key_path: String,
    jump_passphrase: String,
    // Local forwards (-L), one "localPort:remoteHost:remotePort" per line.
    forwards_text: String,
    // Commands run automatically after connecting (one per line).
    on_connect: String,
    // Request X11 forwarding (run remote GUI apps via a local X server).
    x11: bool,
    error: String,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            name: String::new(),
            group: String::new(),
            host: String::new(),
            port: "22".to_string(),
            user: String::new(),
            auth: AuthKind::Password,
            password: String::new(),
            key_path: String::new(),
            passphrase: String::new(),
            jump_enabled: false,
            jump_host: String::new(),
            jump_port: "22".to_string(),
            jump_user: String::new(),
            jump_auth: AuthKind::Password,
            jump_password: String::new(),
            jump_key_path: String::new(),
            jump_passphrase: String::new(),
            forwards_text: String::new(),
            on_connect: String::new(),
            x11: false,
            save_secret: true,
            error: String::new(),
        }
    }
}

pub struct TerminalManager {
    saved: Vec<SavedSession>,
    tabs: Vec<Session>,
    active: Option<usize>, // None => the "new session" page
    form: Form,
    theme: usize,
    font_size: f32,
    broadcast: bool, // MultiExec: mirror keystrokes to all connected tabs
    snippets: Vec<Snippet>,
    snip_name: String,
    snip_cmd: String,
    palette_open: bool,
    palette_query: String,
    // AI command bar (multi-vendor).
    ai_open: bool,
    ai_key: String,
    ai_model: String,
    ai_provider: usize, // index into PROVIDERS
    ai_base: String,    // API base URL (editable, esp. for 自定义)
    // When set, the next AI result is an inline "?" request → drop the generated
    // command into this tab's input bar instead of the AI window.
    ai_inline_tab: Option<usize>,
    ai_input: String,
    ai_result: String,
    ai_result_is_cmd: bool,
    ai_busy: bool,
    ai_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    // Active AI: proactively suggest the next command after one finishes.
    active_ai: bool,
    ai_sugg: Option<String>,                       // current suggestion text
    ai_sugg_tab: Option<usize>,                    // which tab it's for
    ai_sugg_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    ai_sugg_key: Option<(usize, usize)>,           // (tab, finished-block-count) last fired for
    // Redact secrets (keys/tokens) before sending any text to the AI provider.
    ai_redact: bool,
    // Pending destructive-command confirmation: (tab, command, reason).
    danger_confirm: Option<(usize, String, String)>,
    // Pending keyboard-interactive challenge (2FA etc.): (tab, instruction, fields).
    auth_prompt: Option<AuthPrompt>,
    // Split view: show the active tab beside another, sharing the content area.
    split: bool,
    split_other: Option<usize>,
    active_pane: u8, // 0 = left (active tab), 1 = right (split_other)
    // Settings window + scrollback preference.
    settings_open: bool,
    scrollback: usize,
    // Output triggers (regex highlight / auto-respond / notify).
    triggers: Vec<Trigger>,
    trig_re: Vec<Option<regex::Regex>>, // compiled, parallel to `triggers`
    trig_pattern: String,
    trig_color: [f32; 3],
    trig_highlight: bool,
    trig_send: String,
    trig_notify: bool,
    // AI agent loop.
    agent: Option<AgentState>,
    agent_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    // Command-block extras.
    blocks_fav_only: bool,
    // Pending parameterized-snippet fill: (tab, template, [(param, value)]).
    snip_fill: Option<(usize, String, Vec<(String, String)>)>,
    // Runnable-markdown notebook.
    notebook_open: bool,
    notebook_text: String,
    notebook_loaded: bool,
    notebook_edit: bool,
    // Global command-history search (across all tabs).
    hist_search_open: bool,
    hist_search_query: String,
    // Pending tab rename: (tab index, editable title).
    tab_rename: Option<(usize, String)>,
    // Persistent left panel: tabs [会话 | 文件(SFTP)].
    sidebar_open: bool,
    sess_filter: String,
    left_tab: u8, // 0 = 会话, 1 = 文件(SFTP)
}

/// State for the AI agent loop (run → read output → decide).
struct AgentState {
    tab: usize,
    messages: Vec<(String, String)>, // (role, content)
    status: AgentStatus,
    await_blocks: Option<usize>, // blocks.len() when a command was issued
}

enum AgentStatus {
    Thinking,
    Confirm(String), // proposed command
    Running(String),
    Done(String),
    Failed(String),
}

/// A pending keyboard-interactive challenge awaiting the user's answers.
struct AuthPrompt {
    tab: usize,
    instruction: String,
    fields: Vec<(String, bool, String)>, // (prompt, echo, answer)
}

impl Default for TerminalManager {
    fn default() -> Self {
        let (theme, font_size, scrollback) = ssh::load_prefs();
        let triggers = ssh::load_triggers();
        let trig_re = compile_triggers(&triggers);
        // Resolve saved AI provider prefs (fall back to the first provider).
        let (ai_prov_id, ai_base_saved, ai_model_saved) = ssh::load_ai_prefs();
        let ai_provider = PROVIDERS
            .iter()
            .position(|p| p.id == ai_prov_id)
            .unwrap_or(0);
        let ai_base = if ai_base_saved.is_empty() {
            PROVIDERS[ai_provider].base.to_string()
        } else {
            ai_base_saved
        };
        let ai_model = if ai_model_saved.is_empty() {
            PROVIDERS[ai_provider]
                .models
                .first()
                .map(|m| m.0)
                .unwrap_or("")
                .to_string()
        } else {
            ai_model_saved
        };
        let ai_key = ssh::load_ai_key_for(PROVIDERS[ai_provider].id).unwrap_or_default();
        Self {
            saved: ssh::load_sessions(),
            tabs: Vec::new(),
            active: None,
            form: Form::default(),
            theme,
            font_size,
            broadcast: false,
            snippets: ssh::load_snippets(),
            snip_name: String::new(),
            snip_cmd: String::new(),
            palette_open: false,
            palette_query: String::new(),
            ai_open: false,
            ai_key,
            ai_model,
            ai_provider,
            ai_base,
            ai_inline_tab: None,
            ai_input: String::new(),
            ai_result: String::new(),
            ai_result_is_cmd: false,
            ai_busy: false,
            ai_rx: None,
            active_ai: false,
            ai_sugg: None,
            ai_sugg_tab: None,
            ai_sugg_rx: None,
            ai_sugg_key: None,
            ai_redact: true,
            danger_confirm: None,
            auth_prompt: None,
            split: false,
            split_other: None,
            active_pane: 0,
            settings_open: false,
            scrollback,
            triggers,
            trig_re,
            trig_pattern: String::new(),
            trig_color: [0.9, 0.7, 0.2],
            trig_highlight: true,
            trig_send: String::new(),
            trig_notify: false,
            agent: None,
            agent_rx: None,
            blocks_fav_only: false,
            snip_fill: None,
            notebook_open: false,
            notebook_text: String::new(),
            notebook_loaded: false,
            notebook_edit: false,
            hist_search_open: false,
            hist_search_query: String::new(),
            tab_rename: None,
            sidebar_open: true,
            sess_filter: String::new(),
            left_tab: 0,
        }
    }
}

/// Compile each trigger's regex (None on bad pattern), parallel to the list.
fn compile_triggers(triggers: &[Trigger]) -> Vec<Option<regex::Regex>> {
    triggers
        .iter()
        .map(|t| regex::Regex::new(&t.pattern).ok())
        .collect()
}

impl TerminalManager {
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let active = self.pump_events();
        // Global command-palette toggle (Ctrl+Shift+P), consumed so it never
        // reaches the focused terminal below.
        if ui.input_mut(|i| {
            i.consume_key(
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                egui::Key::P,
            )
        }) {
            self.palette_open = !self.palette_open;
            self.palette_query.clear();
        }
        // Global AI toggle (Ctrl+Shift+A), consumed so it never reaches the shell.
        if ui.input_mut(|i| {
            i.consume_key(
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                egui::Key::A,
            )
        }) {
            self.ai_open = !self.ai_open;
        }
        // Poll AI results every frame (so inline "?" requests resolve even when
        // the AI window is closed).
        self.ai_poll(ui.ctx());
        self.active_ai_tick();
        // Font zoom: Ctrl+= / Ctrl+- / Ctrl+0 (consumed so the shell never sees them).
        let old_font = self.font_size;
        ui.input_mut(|i| {
            if i.consume_key(egui::Modifiers::CTRL, egui::Key::Equals)
                || i.consume_key(egui::Modifiers::CTRL, egui::Key::Plus)
            {
                self.font_size = (self.font_size + 1.0).min(30.0);
            }
            if i.consume_key(egui::Modifiers::CTRL, egui::Key::Minus) {
                self.font_size = (self.font_size - 1.0).max(8.0);
            }
            if i.consume_key(egui::Modifiers::CTRL, egui::Key::Num0) {
                self.font_size = FONT_SIZE;
            }
        });
        if self.font_size != old_font {
            ssh::save_prefs(self.theme, self.font_size, self.scrollback);
        }
        self.tab_bar(ui);
        ui.separator();
        // Drawn (and given input priority) before the terminal so its search
        // field swallows keystrokes instead of the shell.
        self.command_palette(ui);
        self.ai_panel(ui);
        self.auth_dialog(ui);
        self.danger_dialog(ui);
        self.settings_window(ui);
        self.snip_fill_window(ui);
        self.notebook_window(ui);
        self.hist_search_window(ui);
        self.rename_window(ui);
        self.agent_tick(ui);
        // Validate the split partner; drop the split if it's gone.
        if self.split {
            match self.split_other {
                Some(j) if j < self.tabs.len() && Some(j) != self.active => {}
                _ => self.split = false,
            }
        }
        // Persistent left panel with [会话 | 文件(SFTP)] tabs.
        if self.sidebar_open {
            egui::Panel::left("ferry_left_panel")
                .resizable(true)
                .default_size(240.0)
                .min_size(130.0)
                .show_inside(ui, |ui| self.left_panel(ui));
        }
        egui::CentralPanel::default().show_inside(ui, |ui| {
        if !self.sidebar_open && ui.small_button("☰ 会话").on_hover_text("显示会话侧栏").clicked() {
            self.sidebar_open = true;
        }
        match self.active {
            Some(i) if i < self.tabs.len() => {
                self.tab_toolbar(ui, i);
                if self.split {
                    let j = self.split_other.unwrap();
                    let mut focus_left = None;
                    egui::Panel::right("ferry_split_pane")
                        .resizable(true)
                        .default_size(ui.available_width() * 0.5)
                        .show_inside(ui, |ui| {
                            if self.terminal_view(ui, j, self.active_pane == 1) {
                                focus_left = Some(false);
                            }
                        });
                    egui::CentralPanel::default().show_inside(ui, |ui| {
                        if self.terminal_view(ui, i, self.active_pane == 0) {
                            focus_left = Some(true);
                        }
                    });
                    if let Some(left) = focus_left {
                        self.active_pane = if left { 0 } else { 1 };
                    }
                } else {
                    // SFTP now lives in the left panel's 文件 tab, so the central
                    // area is just the terminal (or block view).
                    if !self.tabs[i].images.is_empty() {
                        egui::Panel::bottom("ferry_images")
                            .resizable(true)
                            .default_size(190.0)
                            .show_inside(ui, |ui| {
                                self.images_panel(ui, i);
                            });
                    }
                    let block_mode = self.tabs[i].block_view
                        && (!self.tabs[i].local || integration_snippet(&self.tabs[i]).is_some());
                    if block_mode {
                        // Full-area block view. Falls back to the live grid for
                        // TUI apps (alternate screen) so vim/htop stay interactive.
                        let alt = self.tabs[i].parser.screen().alternate_screen();
                        if alt {
                            egui::CentralPanel::default().show_inside(ui, |ui| {
                                self.terminal_view(ui, i, true);
                            });
                        } else {
                            egui::Panel::bottom("block_input")
                                .resizable(false)
                                .show_inside(ui, |ui| {
                                    self.block_input_bar(ui, i);
                                });
                            egui::CentralPanel::default().show_inside(ui, |ui| {
                                self.blocks_panel(ui, i);
                            });
                        }
                    } else {
                        self.terminal_view(ui, i, true);
                    }
                }
            }
            _ => {
                self.active = None;
                self.new_session_page(ui);
            }
        }
        });
        // Repaint fast while output is flowing, slowly when idle (poll for data).
        if !self.tabs.is_empty() || self.palette_open {
            if active {
                ui.ctx().request_repaint();
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
    }

    /// Fuzzy launcher over open tabs + saved sessions (Ctrl+Shift+P).
    pub(super) fn command_palette(&mut self, ui: &mut egui::Ui) {
        if !self.palette_open {
            return;
        }
        let needle = self.palette_query.to_lowercase();
        let hit = |hay: &str| needle.is_empty() || hay.to_lowercase().contains(&needle);

        enum Act {
            Switch(usize),
            Connect(usize),
            Snippet(usize),
            New,
        }
        // Build the ranked candidate list (tabs, snippets, saved, then "new").
        let mut acts: Vec<(Act, String)> = Vec::new();
        for (i, s) in self.tabs.iter().enumerate() {
            if hit(&s.title) {
                acts.push((Act::Switch(i), format!("🖥  {}", s.title)));
            }
        }
        if self.active.is_some() {
            // Snippets only make sense with a terminal to send them to.
            for (i, sn) in self.snippets.iter().enumerate() {
                if hit(&format!("{} {}", sn.name, sn.command)) {
                    acts.push((Act::Snippet(i), format!("⌨ {}  ›  {}", sn.name, sn.command)));
                }
            }
        }
        for (i, s) in self.saved.iter().enumerate() {
            let hay = format!("{} {} {}", s.name, s.user, s.host);
            if hit(&hay) {
                let kind = if s.auth == AuthKind::Key { "🔑" } else { "🔒" };
                acts.push((
                    Act::Connect(i),
                    format!("🔌 {}  ({kind} {}@{}:{})", s.name, s.user, s.host, s.port),
                ));
            }
        }
        if hit("新建 新会话 new session") {
            acts.push((Act::New, "➕ 新建会话…".to_string()));
        }

        // Consume Enter / Esc up front so they don't leak to the shell below.
        let enter = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let mut do_close = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let mut chosen: Option<usize> = None;
        let mut win_open = true;
        egui::Window::new("命令面板")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 80.0])
            .fixed_size([480.0, 0.0])
            .open(&mut win_open)
            .show(ui.ctx(), |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.palette_query)
                        .hint_text("搜索会话 / 标签…  (Enter 打开, Esc 关闭)")
                        .desired_width(f32::INFINITY),
                );
                edit.request_focus();
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if acts.is_empty() {
                            ui.label(egui::RichText::new("无匹配项").color(Color32::GRAY));
                        }
                        for (idx, (_act, label)) in acts.iter().enumerate() {
                            if ui
                                .selectable_label(idx == 0, label.as_str())
                                .clicked()
                            {
                                chosen = Some(idx);
                            }
                        }
                    });
            });

        if enter && !acts.is_empty() {
            chosen = Some(0);
        }
        if !win_open {
            do_close = true;
        }
        if let Some(idx) = chosen {
            match &acts[idx].0 {
                Act::Switch(i) => self.active = Some(*i),
                Act::Connect(i) => self.connect_saved(*i),
                Act::Snippet(i) => {
                    if let (Some(active), Some(sn)) = (self.active, self.snippets.get(*i)) {
                        if active < self.tabs.len() {
                            let tmpl = sn.command.clone();
                            let params = parse_params(&tmpl);
                            if params.is_empty() {
                                let mut bytes = tmpl.into_bytes();
                                bytes.push(b'\n');
                                self.tabs[active].handle.send_input(bytes);
                                self.tabs[active].scrollback = 0;
                            } else {
                                // Parameterized workflow: ask for values first.
                                self.snip_fill = Some((
                                    active,
                                    tmpl,
                                    params.into_iter().map(|p| (p, String::new())).collect(),
                                ));
                            }
                        }
                    }
                }
                Act::New => self.active = None,
            }
            do_close = true;
        }
        if do_close {
            self.palette_open = false;
            self.palette_query.clear();
        }
    }

    /// Drain all sessions' events; returns true if anything arrived this frame.
    pub(super) fn pump_events(&mut self) -> bool {
        let mut any = false;
        let mut new_auth: Option<AuthPrompt> = None;
        for (ti, s) in self.tabs.iter_mut().enumerate() {
            while let Some(ev) = s.handle.try_event() {
                any = true;
                match ev {
                    SshEvent::Connected => {
                        s.connected = true;
                        s.exited_clean = false;
                        s.reconnect_tries = 0;
                        s.status = "已连接".to_string();
                        // Run the per-session login script once per connection.
                        if !s.on_connect.trim().is_empty() && !s.on_connect_sent {
                            s.on_connect_sent = true;
                            let mut script = String::new();
                            for line in s.on_connect.lines() {
                                let l = line.trim_end();
                                if !l.trim().is_empty() {
                                    script.push_str(l);
                                    script.push('\n');
                                }
                            }
                            if !script.is_empty() {
                                s.handle.send_input(script.into_bytes());
                            }
                        }
                    }
                    SshEvent::Data(bytes) => {
                        s.parser.process(&bytes);
                        scan_stream(s, &bytes);
                        scan_sixel(s, &bytes);
                        s.trig_buf
                            .push_str(&strip_ansi(&String::from_utf8_lossy(&bytes)));
                        if let Some(f) = &mut s.log {
                            use std::io::Write;
                            let _ = f.write_all(&bytes);
                        }
                    }
                    SshEvent::Exited => s.exited_clean = true,
                    SshEvent::Closed => {
                        let was_up = s.connected;
                        s.connected = false;
                        // Auto-reconnect only on an unexpected drop (not a clean exit).
                        if s.auto_reconnect && was_up && !s.exited_clean && s.reconnect_tries < 5 {
                            s.reconnect_at =
                                Some(std::time::Instant::now() + std::time::Duration::from_secs(3));
                            s.status = "连接断开，3 秒后自动重连…".to_string();
                        } else {
                            s.status = "连接已关闭".to_string();
                        }
                    }
                    SshEvent::Error(e) => {
                        s.connected = false;
                        s.status = format!("错误：{e}");
                    }
                    SshEvent::AuthPrompt {
                        instruction,
                        prompts,
                    } => {
                        new_auth = Some(AuthPrompt {
                            tab: ti,
                            instruction,
                            fields: prompts
                                .into_iter()
                                .map(|(p, echo)| (p, echo, String::new()))
                                .collect(),
                        });
                    }
                }
            }
            // SFTP events (drained first, then applied, to avoid borrow clashes).
            let mut sftp_evs = Vec::new();
            if let Some(sf) = &s.sftp {
                while let Some(ev) = sf.try_event() {
                    sftp_evs.push(ev);
                }
            }
            if !sftp_evs.is_empty() {
                any = true;
            }
            for ev in sftp_evs {
                match ev {
                    SftpEvent::Ready { cwd } => s.cwd = cwd,
                    SftpEvent::Listing { path, entries } => {
                        s.cwd = path;
                        s.entries = entries;
                        s.sftp_status.clear();
                        s.sftp_progress = None;
                    }
                    SftpEvent::Progress { done, total } => s.sftp_progress = Some((done, total)),
                    SftpEvent::Done(m) => {
                        s.sftp_status = m;
                        s.sftp_progress = None;
                        if let Some(sf) = &s.sftp {
                            sf.list(s.cwd.clone()); // refresh after upload/download
                        }
                    }
                    SftpEvent::Error(e) => {
                        s.sftp_status = format!("错误: {e}");
                        s.sftp_progress = None;
                    }
                }
            }
            // Tunnel status events.
            let mut t_evs = Vec::new();
            if let Some(t) = &s.tunnel {
                while let Some(e) = t.try_event() {
                    t_evs.push(e);
                }
            }
            for e in t_evs {
                any = true;
                match e {
                    TunnelEvent::Listening(p) => {
                        if !s.tunnel_ports.contains(&p) {
                            s.tunnel_ports.push(p);
                        }
                        s.tunnel_status.clear();
                    }
                    TunnelEvent::Error(m) => s.tunnel_status = m,
                    TunnelEvent::Closed => s.tunnel_ports.clear(),
                }
            }
            // Install shell integration (OSC 7 + OSC 133) once the shell is up and
            // either cwd-follow or command blocks need it.
            if (s.follow_cwd || s.block_view || s.force_integ) && s.connected && !s.integ_injected {
                if let Some(snip) = integration_snippet(s) {
                    // Heads-up so the one-time config line isn't a surprise.
                    s.parser.process(
                        "\r\n\x1b[2m[Ferry] 正在启用命令块 / 目录跟随（一次性注入 shell 集成，下一行是配置命令）\x1b[0m\r\n"
                            .as_bytes(),
                    );
                    s.handle.send_input(snip.as_bytes().to_vec());
                    s.integ_injected = true;
                }
            }
            // "Follow terminal" — when the shell cd's somewhere new, sync SFTP.
            if s.follow_cwd {
                if let Some(sf) = &s.sftp {
                    if !s.shell_cwd.is_empty()
                        && s.shell_cwd != s.cwd
                        && s.shell_cwd != s.follow_last
                    {
                        sf.list(s.shell_cwd.clone());
                        s.follow_last = s.shell_cwd.clone();
                        any = true;
                    }
                }
            }
        }
        if new_auth.is_some() {
            self.auth_prompt = new_auth;
        }
        // Output triggers: match completed lines → auto-respond / notify.
        if !self.triggers.is_empty() {
            // Extract completed lines per tab (mutates trig_buf only).
            let mut per_tab: Vec<(usize, Vec<String>)> = Vec::new();
            for (i, s) in self.tabs.iter_mut().enumerate() {
                if !s.trig_buf.contains('\n') {
                    if s.trig_buf.len() > 8192 {
                        s.trig_buf.clear();
                    }
                    continue;
                }
                let mut lines = Vec::new();
                while let Some(nl) = s.trig_buf.find('\n') {
                    let line: String = s.trig_buf.drain(..=nl).collect();
                    lines.push(line.trim_end().to_string());
                }
                per_tab.push((i, lines));
            }
            // Match + apply (triggers/trig_re immutable; tabs by index).
            for (i, lines) in &per_tab {
                for line in lines {
                    for (ti, t) in self.triggers.iter().enumerate() {
                        if !t.enabled {
                            continue;
                        }
                        let Some(Some(re)) = self.trig_re.get(ti) else {
                            continue;
                        };
                        if re.is_match(line) {
                            if !t.send.is_empty() {
                                let mut b = t.send.clone().into_bytes();
                                b.push(b'\n');
                                if let Some(s) = self.tabs.get(*i) {
                                    s.handle.send_input(b);
                                }
                            }
                            if t.notify {
                                if let Some(s) = self.tabs.get_mut(*i) {
                                    s.status = format!("⚠ 触发：{}", t.pattern);
                                }
                                any = true;
                            }
                        }
                    }
                }
            }
        }
        // Fire any due auto-reconnects.
        let now = std::time::Instant::now();
        let due: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, s)| s.reconnect_at.is_some_and(|t| now >= t))
            .map(|(i, _)| i)
            .collect();
        for i in due {
            self.tabs[i].reconnect_at = None;
            self.tabs[i].reconnect_tries += 1;
            self.do_reconnect(i);
            any = true;
        }
        any
    }

    pub(super) fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let mut clicked: Option<usize> = None;
        let mut close: Option<usize> = None;
        let mut new_page = false;
        let mut rename: Option<usize> = None;
        let mut clone: Option<usize> = None;
        let mut move_left: Option<usize> = None;
        let mut move_right: Option<usize> = None;
        let mut ai_open = self.ai_open;
        let mut toggle_split = false;
        let mut toggle_settings = false;
        let mut toggle_notebook = false;
        let mut toggle_hist = false;
        let ntabs = self.tabs.len();
        ui.horizontal(|ui| {
            for (i, s) in self.tabs.iter().enumerate() {
                let dot = if s.connected { "● " } else { "○ " };
                let lbl = ui.selectable_label(self.active == Some(i), format!("{dot}{}", s.title));
                if lbl.clicked() {
                    clicked = Some(i);
                }
                if lbl.double_clicked() {
                    rename = Some(i);
                }
                lbl.context_menu(|ui| {
                    if ui.button("✏ 重命名").clicked() {
                        rename = Some(i);
                        ui.close();
                    }
                    if ui.button("⧉ 克隆").clicked() {
                        clone = Some(i);
                        ui.close();
                    }
                    ui.separator();
                    if ui.add_enabled(i > 0, egui::Button::new("← 左移")).clicked() {
                        move_left = Some(i);
                        ui.close();
                    }
                    if ui
                        .add_enabled(i + 1 < ntabs, egui::Button::new("右移 →"))
                        .clicked()
                    {
                        move_right = Some(i);
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("× 关闭").clicked() {
                        close = Some(i);
                        ui.close();
                    }
                });
                if ui.small_button("×").clicked() {
                    close = Some(i);
                }
                ui.add_space(4.0);
            }
            if ui.button("➕ 新建").clicked() {
                new_page = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .selectable_label(self.settings_open, "⚙ 设置")
                    .on_hover_text("主题 / 字号 / 回看 / 触发器 / 快捷键")
                    .clicked()
                {
                    toggle_settings = true;
                }
                if ui
                    .selectable_label(ai_open, "✨ AI")
                    .on_hover_text("AI 命令栏：自然语言生成命令 / 解释报错（Ctrl+Shift+A；或在输入框以 ? 开头直接问）")
                    .clicked()
                {
                    ai_open = !ai_open;
                }
                if ui
                    .selectable_label(self.split, "⊟ 分屏")
                    .on_hover_text("左右分屏：与另一个标签并排（点哪边哪边获得键盘）")
                    .clicked()
                {
                    toggle_split = true;
                }
                if ui
                    .selectable_label(self.notebook_open, "📓 笔记")
                    .on_hover_text("可运行的 Markdown 笔记本：$ 命令 / 代码块一键发送")
                    .clicked()
                {
                    toggle_notebook = true;
                }
                if ui
                    .selectable_label(self.hist_search_open, "🔎 历史")
                    .on_hover_text("跨全部标签搜索命令历史，可一键重跑/复制")
                    .clicked()
                {
                    toggle_hist = true;
                }
            });
        });
        self.ai_open = ai_open;
        if toggle_settings {
            self.settings_open = !self.settings_open;
        }
        if toggle_notebook {
            self.notebook_open = !self.notebook_open;
        }
        if toggle_hist {
            self.hist_search_open = !self.hist_search_open;
        }
        if toggle_split {
            if self.split {
                self.split = false;
            } else if let Some(a) = self.active {
                if let Some(j) = (0..self.tabs.len()).find(|&j| j != a) {
                    self.split_other = Some(j);
                } else {
                    // Only one tab: open a second pane (duplicate the session).
                    let (cfg, fwd, local, prog, title) = {
                        let s = &self.tabs[a];
                        (s.config.clone(), s.forwards.clone(), s.local, s.program.clone(), s.title.clone())
                    };
                    if local {
                        self.open_local(title, prog);
                    } else {
                        self.open_tab(format!("{title} #2"), cfg, fwd);
                    }
                    self.split_other = Some(self.tabs.len() - 1);
                    self.active = Some(a);
                }
                self.split = self.split_other.is_some();
                self.active_pane = 0;
            }
        }
        if let Some(i) = clicked {
            self.active = Some(i);
        }
        if new_page {
            self.active = None;
        }
        if let Some(i) = rename {
            if let Some(s) = self.tabs.get(i) {
                self.tab_rename = Some((i, s.title.clone()));
            }
        }
        if let Some(i) = clone {
            self.clone_tab(i);
        }
        if let Some(i) = move_left {
            self.move_tab(i, true);
        }
        if let Some(i) = move_right {
            self.move_tab(i, false);
        }
        if let Some(i) = close {
            self.tabs.remove(i);
            self.split = false; // indices shift; drop any split
            self.active = match self.active {
                Some(a) if a == i => None,
                Some(a) if a > i => Some(a - 1),
                other => other,
            };
        }
    }

    /// Duplicate tab `i` (reconnect with the same config / program).
    pub(super) fn clone_tab(&mut self, i: usize) {
        let Some(s) = self.tabs.get(i) else { return };
        let (cfg, fwd, local, prog, title) = (
            s.config.clone(),
            s.forwards.clone(),
            s.local,
            s.program.clone(),
            s.title.clone(),
        );
        if local {
            self.open_local(format!("{title} (副本)"), prog);
        } else {
            self.open_tab(format!("{title} (副本)"), cfg, fwd);
        }
    }

    /// Move tab `i` left/right by one, keeping it active and dropping any split.
    pub(super) fn move_tab(&mut self, i: usize, left: bool) {
        let j = if left {
            i.checked_sub(1)
        } else if i + 1 < self.tabs.len() {
            Some(i + 1)
        } else {
            None
        };
        let Some(j) = j else { return };
        self.tabs.swap(i, j);
        self.split = false;
        self.split_other = None;
        self.active = match self.active {
            Some(a) if a == i => Some(j),
            Some(a) if a == j => Some(i),
            other => other,
        };
    }

    /// Modal to rename the active-renaming tab.
    pub(super) fn rename_window(&mut self, ui: &mut egui::Ui) {
        if self.tab_rename.is_none() {
            return;
        }
        let mut open = true;
        let mut apply = false;
        let mut cancel = false;
        egui::Window::new("重命名标签")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ui.ctx(), |ui| {
                let (_, name) = self.tab_rename.as_mut().unwrap();
                let r = ui.text_edit_singleline(name);
                r.request_focus();
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    apply = true;
                }
                ui.horizontal(|ui| {
                    if ui.button("确定").clicked() {
                        apply = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
            });
        if apply {
            if let Some((i, name)) = self.tab_rename.take() {
                let name = name.trim().to_string();
                if !name.is_empty() {
                    if let Some(s) = self.tabs.get_mut(i) {
                        s.title = name;
                    }
                }
            }
        } else if !open || cancel {
            self.tab_rename = None;
        }
    }

    /// Merge in imported sessions, skipping name collisions; returns how many were added.
    pub(super) fn import_sessions(&mut self, incoming: Vec<SavedSession>) -> usize {
        let mut added = 0;
        for s in incoming {
            if !self.saved.iter().any(|e| e.name == s.name) {
                self.saved.push(s);
                added += 1;
            }
        }
        if added > 0 {
            ssh::save_sessions(&self.saved);
        }
        added
    }

    pub(super) fn tab_toolbar(&mut self, ui: &mut egui::Ui, i: usize) {
        let mut reconnect = false;
        let mut clear_screen = false;
        let mut goto_files = false;
        {
            let s = &mut self.tabs[i];
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&s.status).color(Color32::GRAY));
                if !s.connected && ui.button("🔄 重连").clicked() {
                    reconnect = true;
                }
                ui.separator();
                if s.local {
                    ui.label(egui::RichText::new("本地终端").color(Color32::GRAY));
                    // WSL / PowerShell support command blocks; cmd doesn't.
                    if integration_snippet(s).is_some() {
                        if ui.selectable_label(!s.block_view, "终端").clicked() {
                            s.block_view = false;
                        }
                        if ui
                            .selectable_label(s.block_view, "块视图")
                            .on_hover_text("块视图（命令显示成卡片）")
                            .clicked()
                        {
                            s.block_view = true;
                        }
                    }
                } else {
                    if ui
                        .button("📁 文件(SFTP)")
                        .on_hover_text("在左侧「文件」标签浏览 / 传输")
                        .clicked()
                    {
                        goto_files = true;
                    }
                    if ui.selectable_label(!s.block_view, "终端").clicked() {
                        s.block_view = false;
                    }
                    if ui
                        .selectable_label(s.block_view, "块视图")
                        .on_hover_text("块视图：命令成卡片 + 底部输入条（TUI 程序自动切实时终端）")
                        .clicked()
                    {
                        s.block_view = true;
                    }
                }
                if !s.tunnel_ports.is_empty() {
                    ui.separator();
                    let ports = s
                        .tunnel_ports
                        .iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.label(
                        egui::RichText::new(format!("🔀 转发 127.0.0.1:{ports}"))
                            .color(Color32::from_rgb(120, 180, 120)),
                    )
                    .on_hover_text("本地端口转发 (-L) 已开启");
                }
                if !s.tunnel_status.is_empty() {
                    ui.label(
                        egui::RichText::new(format!("隧道: {}", s.tunnel_status))
                            .color(Color32::from_rgb(200, 140, 60)),
                    );
                }
                ui.separator();
                let recording = s.log.is_some();
                let rec_label = if recording { "⏹ 停止录制" } else { "⏺ 录制" };
                if ui
                    .selectable_label(recording, rec_label)
                    .on_hover_text("把终端输出录制到日志文件（原始字节）")
                    .clicked()
                {
                    if recording {
                        s.log = None; // drop flushes & closes
                        s.status = "已停止录制".to_string();
                    } else {
                        match open_log(&s.title) {
                            Ok((file, path)) => {
                                s.log = Some(file);
                                s.log_path = path;
                                s.status = "● 录制中".to_string();
                            }
                            Err(e) => s.status = format!("录制失败: {e}"),
                        }
                    }
                }
                if recording {
                    if ui.small_button("📂").on_hover_text(&s.log_path).clicked() {
                        if let Some(dir) = ssh::session_log_dir() {
                            let _ = open::that(dir);
                        }
                    }
                }
                ui.separator();
                if ui
                    .button("🧹 清屏")
                    .on_hover_text("清空回滚缓冲并重绘当前提示符")
                    .clicked()
                {
                    clear_screen = true;
                }
            });
        }
        if clear_screen {
            let (rows, cols) = self.tabs[i].parser.screen().size();
            self.tabs[i].parser = vt100::Parser::new(rows, cols, self.scrollback);
            self.tabs[i].scrollback = 0;
            // Ctrl+L so the shell repaints its prompt onto the now-blank screen.
            self.tabs[i].handle.send_input(vec![0x0c]);
        }
        if reconnect {
            self.tabs[i].reconnect_at = None;
            self.tabs[i].reconnect_tries = 0;
            self.do_reconnect(i);
        }
        if goto_files {
            self.left_tab = 1;
            self.sidebar_open = true;
        }
        ui.separator();
    }

    /// Bottom dock: inline images (sixel) received from the terminal stream.
    pub(super) fn images_panel(&mut self, ui: &mut egui::Ui, i: usize) {
        let mut clear = false;
        let mut save: Option<usize> = None;
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("🖼 图片 {}", self.tabs[i].images.len())).strong(),
            );
            if ui.small_button("清空").clicked() {
                clear = true;
            }
            ui.label(
                egui::RichText::new("终端输出的 sixel 图像（如 img2sixel / gnuplot）")
                    .size(11.0)
                    .color(Color32::GRAY),
            );
        });
        egui::ScrollArea::horizontal()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (idx, img) in self.tabs[i].images.iter_mut().enumerate() {
                        if img.tex.is_none() {
                            let ci = egui::ColorImage::from_rgba_unmultiplied(
                                [img.w, img.h],
                                &img.rgba,
                            );
                            img.tex = Some(ui.ctx().load_texture(
                                format!("sixel_{i}_{idx}"),
                                ci,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                        if let Some(tex) = &img.tex {
                            ui.vertical(|ui| {
                                ui.add(
                                    egui::Image::new(tex)
                                        .max_size(egui::vec2(420.0, 150.0))
                                        .fit_to_original_size(1.0),
                                );
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{}×{}", img.w, img.h))
                                            .size(10.5)
                                            .color(Color32::GRAY),
                                    );
                                    if ui.small_button("💾").on_hover_text("保存为 BMP").clicked() {
                                        save = Some(idx);
                                    }
                                });
                            });
                            ui.add_space(6.0);
                        }
                    }
                });
            });
        if clear {
            self.tabs[i].images.clear();
        }
        if let Some(idx) = save {
            if let Some(img) = self.tabs[i].images.get(idx) {
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name("image.bmp")
                    .add_filter("BMP", &["bmp"])
                    .save_file()
                {
                    let _ = std::fs::write(path, encode_bmp(img.w, img.h, &img.rgba));
                }
            }
        }
    }

    /// Any modal window/overlay that should own the keyboard — so the terminal
    /// grid and block-input editor must NOT steal focus back from its fields.
    pub(super) fn modal_open(&self) -> bool {
        self.ai_open
            || self.settings_open
            || self.notebook_open
            || self.hist_search_open
            || self.palette_open
            || self.snip_fill.is_some()
            || self.auth_prompt.is_some()
            || self.danger_confirm.is_some()
            || self.tab_rename.is_some()
    }

    /// Render terminal tab `idx`. `focused` controls keyboard/focus ownership
    /// (false for the unfocused pane of a split). Returns true if clicked.
    pub(super) fn terminal_view(&mut self, ui: &mut egui::Ui, idx: usize, focused: bool) -> bool {
        let theme = &THEMES[self.theme.min(THEMES.len() - 1)];
        // While the command palette / a modal window is open it owns the keyboard.
        let palette_open = self.palette_open;
        let modal_open = self.modal_open();
        let broadcasting = self.broadcast;
        let font = egui::FontId::monospace(self.font_size.clamp(8.0, 30.0));
        let (cw, ch) = ui.ctx().fonts_mut(|f| {
            (
                f.glyph_width(&font, 'M').max(1.0),
                f.row_height(&font).max(1.0),
            )
        });
        let s = &mut self.tabs[idx];

        // --- in-terminal search bar (Ctrl+Shift+F) ---
        let mut search_next = false;
        let mut search_prev = false;
        if s.search_open {
            ui.horizontal(|ui| {
                ui.label("🔍");
                ui.add(
                    egui::TextEdit::singleline(&mut s.search_query)
                        .hint_text("查找内容")
                        .desired_width(260.0),
                )
                .request_focus();
                if ui.button("⏶").on_hover_text("上一个 (Shift+Enter)").clicked() {
                    search_prev = true;
                }
                if ui.button("⏷").on_hover_text("下一个 (Enter)").clicked() {
                    search_next = true;
                }
                let n = s.search_hits.len();
                let label = if s.search_query.is_empty() {
                    "Enter 下一个 · Esc 关闭".to_string()
                } else if n == 0 {
                    "无匹配".to_string()
                } else {
                    format!("{}/{}", s.search_pos + 1, n)
                };
                ui.label(egui::RichText::new(label).color(Color32::GRAY).size(12.0));
                if ui.button("×").clicked() {
                    s.search_open = false;
                }
            });
            // Enter / Shift+Enter / Esc while the search box is focused.
            ui.input_mut(|i| {
                if i.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter) {
                    search_prev = true;
                } else if i.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                    search_next = true;
                }
                if i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                    s.search_open = false;
                }
            });
            ui.separator();
        }
        let searching = s.search_open;

        // Sticky header: the command currently executing (between OSC 133 C and D).
        if let Some(b) = s.blocks.last() {
            if b.running && !b.command.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("●").color(Color32::from_rgb(230, 190, 60)));
                    ui.label(
                        egui::RichText::new(format!("正在运行：{}", b.command))
                            .monospace()
                            .color(Color32::from_rgb(210, 210, 160)),
                    );
                });
                ui.separator();
            }
        }

        let avail = ui.available_size();
        let cols = ((avail.x / cw).floor() as u16).max(1);
        let rows = ((avail.y / ch).floor() as u16).max(1);
        if (cols, rows) != (s.cols, s.rows) {
            s.cols = cols;
            s.rows = rows;
            s.parser.screen_mut().set_size(rows, cols);
            s.handle.resize(cols, rows);
        }

        // Recompute match offsets when the query changes; step on next/prev.
        if searching {
            let q = s.search_query.clone();
            if q.is_empty() {
                s.search_hits.clear();
                s.search_last.clear();
            } else if q != s.search_last {
                s.search_hits = search_history(&mut s.parser, &q, cols, rows, s.scrollback);
                s.search_last = q;
                s.search_pos = 0;
                if let Some(&off) = s.search_hits.first() {
                    s.scrollback = off;
                }
            } else if (search_next || search_prev) && !s.search_hits.is_empty() {
                let n = s.search_hits.len();
                s.search_pos = if search_next {
                    (s.search_pos + 1) % n
                } else {
                    (s.search_pos + n - 1) % n
                };
                s.scrollback = s.search_hits[s.search_pos];
            }
        }

        let size = egui::vec2(cols as f32 * cw, rows as f32 * ch);
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        if focused && !palette_open && !modal_open && !searching && !resp.has_focus() {
            resp.request_focus();
        }
        let clicked = resp.clicked() || resp.dragged() || resp.secondary_clicked();
        let cell_at = |p: egui::Pos2| -> (u16, u16) {
            let cx = (((p.x - rect.min.x) / cw).floor() as i32).clamp(0, cols as i32 - 1) as u16;
            let cy = (((p.y - rect.min.y) / ch).floor() as i32).clamp(0, rows as i32 - 1) as u16;
            (cy, cx)
        };
        // If the app turned on mouse reporting, forward mouse to it (Shift bypasses
        // for local selection); otherwise drag-selects / wheel-scrolls scrollback.
        let mods = ui.input(|i| i.modifiers);
        let (mouse_mode, mouse_enc) = {
            let sc = s.parser.screen();
            (sc.mouse_protocol_mode(), sc.mouse_protocol_encoding())
        };
        let app_mouse = mouse_mode != vt100::MouseProtocolMode::None && !mods.shift;
        let mut copy_sel = false;

        if app_mouse {
            let report_motion = matches!(
                mouse_mode,
                vt100::MouseProtocolMode::ButtonMotion | vt100::MouseProtocolMode::AnyMotion
            );
            ui.input(|i| {
                let Some(p) = i.pointer.hover_pos() else { return };
                if !rect.contains(p) {
                    return;
                }
                let (row, col) = cell_at(p);
                for (egbtn, code) in [
                    (egui::PointerButton::Primary, 0u8),
                    (egui::PointerButton::Middle, 1),
                    (egui::PointerButton::Secondary, 2),
                ] {
                    if i.pointer.button_pressed(egbtn) {
                        s.handle.send_input(mouse_seq(mouse_enc, code, col, row, true, false));
                    }
                    if i.pointer.button_released(egbtn) {
                        s.handle.send_input(mouse_seq(mouse_enc, code, col, row, false, false));
                    }
                }
                let dy = i.smooth_scroll_delta.y;
                if dy.abs() >= 1.0 {
                    let code = if dy > 0.0 { 64 } else { 65 };
                    s.handle.send_input(mouse_seq(mouse_enc, code, col, row, true, false));
                }
                if report_motion && i.pointer.button_down(egui::PointerButton::Primary) {
                    s.handle.send_input(mouse_seq(mouse_enc, 0, col, row, true, true));
                }
            });
        } else {
            // Drag to select text.
            if resp.drag_started() {
                if let Some(p) = resp.interact_pointer_pos() {
                    let cpos = cell_at(p);
                    s.sel = Some((cpos, cpos));
                }
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    if let Some((start, _)) = s.sel {
                        s.sel = Some((start, cell_at(p)));
                    }
                }
            }
            // Copy-on-select: when a drag-selection finishes, copy it automatically.
            if resp.drag_stopped() && s.sel.is_some() {
                copy_sel = true;
            }
            if resp.clicked() {
                s.sel = None;
            }
            // Right-click pastes the clipboard.
            if resp.secondary_clicked() {
                if let Ok(text) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                    if !text.is_empty() {
                        s.scrollback = 0;
                        s.handle.send_input(text.into_bytes());
                    }
                }
            }
            // Mouse-wheel scrollback when hovering the terminal.
            if resp.hovered() {
                let dy = ui.input(|i| i.smooth_scroll_delta.y);
                if dy.abs() >= 1.0 {
                    let lines = ((dy.abs() / ch).ceil() as usize).max(1);
                    if dy > 0.0 {
                        s.scrollback = s.scrollback.saturating_add(lines);
                    } else {
                        s.scrollback = s.scrollback.saturating_sub(lines);
                    }
                }
            }
        }
        s.parser.screen_mut().set_scrollback(s.scrollback);
        s.scrollback = s.parser.screen().scrollback(); // clamp to what's available

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme.bg);
        if broadcasting {
            // Red top strip warns that keystrokes go to every connected tab.
            painter.rect_filled(
                egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, rect.min.y + 2.5)),
                0.0,
                Color32::from_rgb(220, 70, 70),
            );
        }

        let sel = s.sel;
        let screen = s.parser.screen();
        // Cells to highlight for the active search (current viewport only).
        let hl: std::collections::HashSet<(u16, u16)> = if searching && !s.search_query.is_empty() {
            highlight_cells(screen, &s.search_query, cols, rows)
        } else {
            std::collections::HashSet::new()
        };
        let trig_hl = trigger_highlights(screen, &self.triggers, &self.trig_re, cols, rows);
        for row in 0..rows {
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else { continue };
                // The right half of a double-width (CJK / emoji) cell is drawn
                // together with its left half — skip it.
                if cell.is_wide_continuation() {
                    continue;
                }
                let width = if cell.is_wide() { 2.0 } else { 1.0 };
                let x = rect.min.x + col as f32 * cw;
                let y = rect.min.y + row as f32 * ch;
                let mut fg = conv(cell.fgcolor(), theme.fg, theme);
                let mut bg = conv(cell.bgcolor(), theme.bg, theme);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let cell_rect =
                    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(cw * width, ch));
                if bg != theme.bg {
                    painter.rect_filled(cell_rect, 0.0, bg);
                }
                if sel.map_or(false, |sl| in_selection(row, col, sl)) {
                    painter.rect_filled(cell_rect, 0.0, SEL);
                }
                if hl.contains(&(row, col)) {
                    painter.rect_filled(cell_rect, 0.0, SEARCH_HL);
                }
                if let Some(c) = trig_hl.get(&(row, col)) {
                    painter.rect_filled(
                        cell_rect,
                        0.0,
                        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 110),
                    );
                }
                let contents = cell.contents();
                if !contents.is_empty() && contents != " " {
                    painter.text(egui::pos2(x, y), egui::Align2::LEFT_TOP, contents, font.clone(), fg);
                    if cell.bold() {
                        // faux-bold: redraw with a sub-pixel horizontal offset.
                        painter.text(
                            egui::pos2(x + 0.6, y),
                            egui::Align2::LEFT_TOP,
                            contents,
                            font.clone(),
                            fg,
                        );
                    }
                }
                if cell.underline() {
                    let uy = y + ch - 1.5;
                    painter.line_segment(
                        [egui::pos2(x, uy), egui::pos2(x + cw * width, uy)],
                        egui::Stroke::new(1.0, fg),
                    );
                }
            }
        }
        if s.scrollback == 0 && sel.is_none() && !screen.hide_cursor() {
            let (cr, cc) = screen.cursor_position();
            let x = rect.min.x + cc as f32 * cw;
            let y = rect.min.y + cr as f32 * ch;
            painter.rect_filled(
                egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(cw, ch)),
                0.0,
                Color32::from_rgba_unmultiplied(210, 210, 220, 110),
            );
        }
        // Clickable links: underline http(s) URLs; Ctrl+Click opens in the browser.
        let urls = find_urls(screen, rows, cols);
        if !urls.is_empty() {
            let link_col = Color32::from_rgb(110, 170, 235);
            let hover = ui.input(|i| i.pointer.hover_pos());
            let ctrl = mods.ctrl;
            let url_rect = |row: u16, c0: u16, c1: u16| {
                egui::Rect::from_min_max(
                    egui::pos2(rect.min.x + c0 as f32 * cw, rect.min.y + row as f32 * ch),
                    egui::pos2(rect.min.x + c1 as f32 * cw, rect.min.y + (row + 1) as f32 * ch),
                )
            };
            for (_, row, c0, c1) in &urls {
                let ur = url_rect(*row, *c0, *c1);
                let uy = ur.max.y - 1.0;
                painter.line_segment(
                    [egui::pos2(ur.min.x, uy), egui::pos2(ur.max.x, uy)],
                    egui::Stroke::new(1.0, link_col),
                );
                if ctrl && hover.is_some_and(|p| ur.contains(p)) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    painter.rect_filled(
                        ur,
                        0.0,
                        Color32::from_rgba_unmultiplied(110, 170, 235, 40),
                    );
                }
            }
            if ctrl && resp.clicked() {
                if let Some(p) = hover {
                    for (url, row, c0, c1) in &urls {
                        if url_rect(*row, *c0, *c1).contains(p) {
                            let _ = open::that(url);
                            break;
                        }
                    }
                }
            }
        }
        if s.scrollback > 0 {
            painter.text(
                egui::pos2(rect.max.x - 6.0, rect.min.y + 3.0),
                egui::Align2::RIGHT_TOP,
                format!("↑ 回看 -{} 行(敲键 / 滚到底返回)", s.scrollback),
                egui::FontId::proportional(11.0),
                Color32::from_rgb(255, 200, 90),
            );
        }

        // Ctrl+Shift+F toggles search; consumed up front so the shell never sees ^F.
        if !palette_open
            && !modal_open
            && resp.has_focus()
            && ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::F)
            })
        {
            s.search_open = !s.search_open;
            if s.search_open {
                s.search_last.clear(); // force a fresh scan when reopened
            }
        }

        let mut out: Vec<u8> = Vec::new();
        let mut do_copy = false;
        // Only feed keystrokes to the PTY when the grid actually holds the
        // keyboard — otherwise a modal window's text field (AI key, etc.) and the
        // terminal would both receive the same events.
        if focused && !palette_open && !modal_open && !searching && resp.has_focus() {
            ui.input(|i| {
                for ev in &i.events {
                    match ev {
                        egui::Event::Text(t) => out.extend_from_slice(t.as_bytes()),
                        egui::Event::Paste(t) => out.extend_from_slice(t.as_bytes()),
                        egui::Event::Key { key, pressed: true, modifiers, .. } => {
                            if modifiers.ctrl && modifiers.shift && *key == egui::Key::C {
                                do_copy = true;
                            } else if modifiers.ctrl && modifiers.shift && *key == egui::Key::P {
                                // command palette is toggled in `TerminalManager::ui`
                            } else if let Some(b) = key_to_bytes(*key, *modifiers) {
                                out.extend_from_slice(&b);
                            }
                        }
                        _ => {}
                    }
                }
            });
        }
        if do_copy || copy_sel {
            if let Some(selection) = sel {
                let text = extract_selection(screen, selection, cols);
                if !text.is_empty() {
                    ui.ctx().copy_text(text);
                }
            }
        }
        if !out.is_empty() {
            s.scrollback = 0;
            s.sel = None;
            // `s`'s borrow ends here; switch to indexed access so we can also
            // mirror the input to other tabs when broadcasting.
            if self.broadcast {
                for (j, t) in self.tabs.iter().enumerate() {
                    if j != idx && t.connected {
                        t.handle.send_input(out.clone());
                    }
                }
            }
            self.tabs[idx].handle.send_input(out);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(20));
        }
        clicked
    }
}

/// Scan the whole scrollback for `query`, returning the scrollback offsets
/// (ascending = newest first) whose top revealed line matches. Restores the
/// parser's scrollback to `save` before returning.
fn search_history(
    parser: &mut vt100::Parser,
    query: &str,
    cols: u16,
    rows: u16,
    save: usize,
) -> Vec<usize> {
    let q = query.to_lowercase();
    parser.screen_mut().set_scrollback(usize::MAX);
    let max = parser.screen().scrollback();
    let mut hits = Vec::new();
    for off in 0..=max {
        parser.screen_mut().set_scrollback(off);
        let screen = parser.screen();
        // At the live screen (off 0) every row is freshly visible; scrolled back,
        // only the new top row needs checking.
        let scan = if off == 0 { rows } else { 1 };
        let mut found = false;
        for r in 0..scan {
            if row_text(screen, r, cols).to_lowercase().contains(&q) {
                found = true;
                break;
            }
        }
        if found {
            hits.push(off);
        }
    }
    parser.screen_mut().set_scrollback(save);
    hits
}

fn row_text(screen: &vt100::Screen, row: u16, cols: u16) -> String {
    let mut line = String::new();
    for col in 0..cols {
        match screen.cell(row, col) {
            Some(cell) if !cell.contents().is_empty() => line.push_str(cell.contents()),
            _ => line.push(' '),
        }
    }
    line
}

