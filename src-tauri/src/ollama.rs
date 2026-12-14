//! Local models through Ollama (https://ollama.com): the native `/api/chat`
//! endpoint of the Ollama server running on this computer (or on the LAN).
//! No key, no cost; the text never leaves the machine.

use crate::settings::tr;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};

pub const DEFAULT_URL: &str = "http://localhost:11434";
/// Context window asked from Ollama (tokens). Its own default (2–4K) is far
/// too small for a diff or a document.
pub const DEFAULT_CTX: u32 = 32768;

/// Context window from Settings → AI (kept here so `cut_*` and `complete` see it).
static CTX: AtomicU32 = AtomicU32::new(DEFAULT_CTX);

pub fn set_ctx(ctx: u32) {
    CTX.store(if ctx == 0 { DEFAULT_CTX } else { ctx.clamp(2048, 1 << 20) }, Ordering::Relaxed);
}

pub fn ctx() -> u32 {
    CTX.load(Ordering::Relaxed)
}

/// Characters of input that fit the context window: about 3 characters per
/// token, with room left for the system prompt and the answer (also the
/// reasoning of thinking models).
pub fn max_input_chars() -> usize {
    let ctx = ctx() as usize;
    let reserve = (ctx / 4).clamp(1500, 12000);
    ctx.saturating_sub(reserve).max(1000) * 3
}

/// Server address from Settings (empty = localhost:11434, scheme optional).
pub fn base_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    let u = u.strip_suffix("/api").unwrap_or(u);
    if u.is_empty() {
        DEFAULT_URL.to_string()
    } else if u.contains("://") {
        u.to_string()
    } else {
        format!("http://{u}")
    }
}

fn client(timeout_s: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(timeout_s))
        .build()
        .map_err(|e| e.to_string())
}

fn unreachable(base: &str, e: &reqwest::Error) -> String {
    if e.is_timeout() && !e.is_connect() {
        return format!("{} ({e})", tr("Az Ollama nem válaszolt időben.", "Ollama did not answer in time."));
    }
    format!(
        "{} {base}. {} ({e})",
        tr("Nem érhető el az Ollama szerver:", "The Ollama server cannot be reached:"),
        tr("Fut az Ollama? Indítsd el az Ollama alkalmazást vagy az „ollama serve” parancsot.", "Is Ollama running? Start the Ollama app or run „ollama serve”.")
    )
}

/// Thinking models (qwen3, deepseek-r1…) may leave their reasoning in the text:
/// keep only what follows the last `</think>`.
pub fn strip_think(text: &str) -> &str {
    match text.rfind("</think>") {
        Some(i) => &text[i + "</think>".len()..],
        None => text,
    }
}

/// One chat request; the answer text.
pub async fn complete(url: &str, model: &str, system: &str, user: &str) -> Result<String, String> {
    let model = model.trim();
    if model.is_empty() {
        return Err(tr("Nincs kiválasztva Ollama modell (Beállítások → AI).", "No Ollama model is selected (Settings → AI)."));
    }
    let base = base_url(url);
    // `think` is not sent: Ollama then returns the reasoning of thinking models
    // separately (message.thinking), and `think: false` confuses some of them.
    let body = json!({
        "model": model,
        "stream": false,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user },
        ],
        "options": { "num_ctx": ctx() },
    });
    // local models can be slow (loading the model, long inputs on a CPU)
    let resp = client(3600)?
        .post(format!("{base}/api/chat"))
        .json(&body)
        .send()
        .await
        .map_err(|e| unreachable(&base, &e))?;
    let status = resp.status();
    let raw = resp.text().await.map_err(|e| format!("{}: {e}", tr("Hibás válasz", "Invalid response")))?;
    let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = v["error"].as_str().map(str::to_string).unwrap_or_else(|| raw.chars().take(300).collect());
        return Err(match status.as_u16() {
            404 => format!(
                "{} „{model}”. {} ollama pull {model} ({msg})",
                tr("Nincs telepítve az Ollama modell:", "The Ollama model is not installed:"),
                tr("Telepítés:", "Install it with:")
            ),
            c => format!("Ollama {} {c}: {msg}", tr("hiba", "error")),
        });
    }
    crate::usage::record_ollama(model, &v);
    let text = strip_think(v["message"]["content"].as_str().unwrap_or("")).trim().to_string();
    if text.is_empty() {
        return Err(tr("Üres válasz érkezett a modelltől.", "The model returned an empty response."));
    }
    let mut text = text;
    if v["done_reason"].as_str() == Some("length") {
        text.push_str(&tr("\n\n_(A válasz a maximális hossznál megszakadt.)_", "\n\n_(The answer was cut at the maximum length.)_"));
    }
    Ok(text)
}

/// The models installed in Ollama (Settings → AI model list), sorted by name.
#[tauri::command]
pub async fn ollama_models(url: String) -> Result<Vec<String>, String> {
    let base = base_url(&url);
    let resp = client(15)?
        .get(format!("{base}/api/tags"))
        .send()
        .await
        .map_err(|e| unreachable(&base, &e))?;
    if !resp.status().is_success() {
        return Err(format!("Ollama {} {}", tr("hiba", "error"), resp.status().as_u16()));
    }
    let v: Value = resp.json().await.map_err(|e| format!("{}: {e}", tr("Hibás válasz", "Invalid response")))?;
    let mut names: Vec<String> = v["models"]
        .as_array()
        .map(|a| {
            a.iter()
                // embedding-only models cannot chat
                .filter(|m| {
                    m["capabilities"]
                        .as_array()
                        .map_or(true, |c| c.iter().any(|x| x == "completion"))
                })
                .filter_map(|m| m["name"].as_str().or_else(|| m["model"].as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names.dedup();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_forms() {
        assert_eq!(base_url(""), DEFAULT_URL);
        assert_eq!(base_url("  http://localhost:11434/ "), "http://localhost:11434");
        assert_eq!(base_url("192.168.1.5:11434"), "http://192.168.1.5:11434");
        assert_eq!(base_url("http://box:11434/api"), "http://box:11434");
    }

    #[test]
    fn strips_reasoning() {
        assert_eq!(strip_think("hmm, let me see\n</think>\n\nOK").trim(), "OK");
        assert_eq!(strip_think("<think>x</think>OK"), "OK");
        assert_eq!(strip_think("plain"), "plain");
    }

    #[test]
    fn input_budget_follows_ctx() {
        set_ctx(32768);
        assert!(max_input_chars() > 60_000 && max_input_chars() < 98_304);
        set_ctx(0);
        assert_eq!(ctx(), DEFAULT_CTX);
    }
}
