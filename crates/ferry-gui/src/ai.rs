//! Tiny multi-vendor chat client for the terminal's AI command bar.
//! Supports two API shapes: Anthropic Messages (`/v1/messages`) and the
//! OpenAI-compatible Chat Completions (`/chat/completions`, used by OpenAI,
//! DeepSeek, Moonshot/Kimi, 智谱 GLM, 通义千问, Gemini, OpenRouter, Ollama, …).
//! Synchronous (ureq); callers run it on a background thread.

/// A resolved AI endpoint: which provider shape, where, with what key/model.
#[derive(Clone)]
pub struct Endpoint {
    pub key: String,
    pub model: String,
    pub base_url: String,
    /// true → OpenAI-compatible `/chat/completions`; false → Anthropic `/v1/messages`.
    pub openai: bool,
}

impl Endpoint {
    fn url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if self.openai {
            format!("{base}/chat/completions")
        } else {
            format!("{base}/v1/messages")
        }
    }
}

/// Ask the model with a system + user prompt, returning the assistant's text.
pub fn ask(ep: &Endpoint, system: &str, user: &str) -> Result<String, String> {
    if ep.key.trim().is_empty() {
        return Err("未设置 API Key".to_string());
    }
    if ep.openai {
        let body = serde_json::json!({
            "model": ep.model,
            "max_tokens": 1024,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
        });
        post_openai(ep, body)
    } else {
        let body = serde_json::json!({
            "model": ep.model,
            "max_tokens": 1024,
            "system": system,
            "messages": [{ "role": "user", "content": user }],
        });
        post_anthropic(ep, body)
    }
}

/// Multi-turn chat (for the agent loop). `messages` is (role, content) pairs
/// where role is "user" or "assistant".
pub fn ask_chat(
    ep: &Endpoint,
    system: &str,
    messages: &[(String, String)],
) -> Result<String, String> {
    if ep.key.trim().is_empty() {
        return Err("未设置 API Key".to_string());
    }
    if ep.openai {
        let mut msgs = vec![serde_json::json!({ "role": "system", "content": system })];
        for (role, content) in messages {
            msgs.push(serde_json::json!({ "role": role, "content": content }));
        }
        let body = serde_json::json!({
            "model": ep.model,
            "max_tokens": 1024,
            "messages": msgs,
        });
        post_openai(ep, body)
    } else {
        let msgs: Vec<serde_json::Value> = messages
            .iter()
            .map(|(role, content)| serde_json::json!({ "role": role, "content": content }))
            .collect();
        let body = serde_json::json!({
            "model": ep.model,
            "max_tokens": 1024,
            "system": system,
            "messages": msgs,
        });
        post_anthropic(ep, body)
    }
}

/// POST to an Anthropic-shaped endpoint; extract `content[0].text`.
fn post_anthropic(ep: &Endpoint, body: serde_json::Value) -> Result<String, String> {
    let resp = ureq::post(&ep.url())
        .set("x-api-key", &ep.key)
        .set("anthropic-version", "2023-06-01")
        .set("content-type", "application/json")
        .send_json(body);
    match resp {
        Ok(r) => {
            let v: serde_json::Value = r.into_json().map_err(|e| e.to_string())?;
            let text = v["content"]
                .get(0)
                .and_then(|c| c["text"].as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                Err(format!("空响应: {v}"))
            } else {
                Ok(text)
            }
        }
        Err(ureq::Error::Status(code, r)) => {
            let detail = r.into_string().unwrap_or_default();
            Err(format!("API 错误 {code}: {detail}"))
        }
        Err(e) => Err(format!("请求失败: {e}")),
    }
}

/// POST to an OpenAI-compatible endpoint; extract `choices[0].message.content`.
fn post_openai(ep: &Endpoint, body: serde_json::Value) -> Result<String, String> {
    let resp = ureq::post(&ep.url())
        .set("authorization", &format!("Bearer {}", ep.key))
        .set("content-type", "application/json")
        .send_json(body);
    match resp {
        Ok(r) => {
            let v: serde_json::Value = r.into_json().map_err(|e| e.to_string())?;
            let text = v["choices"]
                .get(0)
                .and_then(|c| c["message"]["content"].as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                Err(format!("空响应: {v}"))
            } else {
                Ok(text)
            }
        }
        Err(ureq::Error::Status(code, r)) => {
            let detail = r.into_string().unwrap_or_default();
            Err(format!("API 错误 {code}: {detail}"))
        }
        Err(e) => Err(format!("请求失败: {e}")),
    }
}

pub const SYS_AGENT: &str =
    "You are a terminal agent on a Linux/bash SSH session. The user gives a goal. \
     Work toward it ONE shell command at a time. Each turn, reply with EXACTLY ONE of:\n\
     - `RUN: <single shell command>` to execute a command, OR\n\
     - `DONE: <short summary>` when the goal is achieved or no command is needed.\n\
     After each command the user message will contain its exit code and output. \
     Keep commands safe and non-interactive. No markdown, no extra prose.";

/// Strip a ```...``` markdown fence if the model wrapped the command in one.
pub fn strip_fence(s: &str) -> String {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("```") {
        // drop an optional language tag on the first line, and the trailing fence
        let inner = rest.splitn(2, '\n').nth(1).unwrap_or(rest);
        return inner.trim_end_matches('`').trim().to_string();
    }
    t.to_string()
}

pub const SYS_NEXT: &str =
    "You predict the single most likely NEXT shell command a developer will run, given \
     recent session context (recent commands, the last command + its exit code, and the \
     current directory). Reply with ONLY the command — no explanation, no markdown, no code \
     fence. If you have no useful suggestion, reply with an empty line.";

pub const SYS_COMMAND: &str =
    "You translate the user's natural-language request into ONE shell command for a \
     Linux/bash server. Reply with ONLY the command — no explanation, no markdown, no code fence.";

pub const SYS_EXPLAIN: &str =
    "You are a concise senior sysadmin. The user pastes terminal output or an error. \
     Explain what it means and the most likely fix, briefly, in Chinese (中文).";

pub const SYS_FIX: &str =
    "A shell command failed (non-zero exit). Given the command, exit code, and output, \
     reply with ONLY a single corrected shell command that fixes the problem — no \
     explanation, no markdown. If you cannot infer a fix, reply with `echo <短中文诊断>`.";
