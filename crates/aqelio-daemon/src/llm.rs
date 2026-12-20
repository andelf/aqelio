//! Optional LLM cleanup pass (the "tone" feature, Superwhisper's cleanup
//! worker equivalent) against any OpenAI-compatible /chat/completions
//! endpoint. Off by default; failures degrade to the raw postprocessed text.

use anyhow::{bail, Result};

use aqelio_core::config::Cleanup;

const TONE_PROMPTS: &[(&str, &str)] = &[
    ("casual", "口语化、自然随意的书面风格"),
    ("semi-casual", "轻松但不失分寸的风格"),
    ("balanced", "平实均衡的书面风格"),
    ("semi-formal", "较为正式的书面风格"),
    ("formal", "正式、严谨的书面风格"),
];

pub fn cleanup_text(cfg: &Cleanup, tone: &str, text: &str) -> Result<String> {
    if text.trim().is_empty() {
        return Ok(text.to_string());
    }
    if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
        bail!("cleanup enabled but cleanup.baseUrl/model not set");
    }
    let tone_desc = TONE_PROMPTS
        .iter()
        .find(|(k, _)| *k == tone)
        .map(|(_, v)| *v)
        .unwrap_or("平实均衡的书面风格");
    let mut system = format!(
        "你是听写文本整理助手。请纠正明显的语音转写错误(同音字、标点、断句),把语气调整为{tone_desc}。\
         不得增删信息、不得回答问题、不要解释;保持原语言(中文输出中文,英文输出英文);\
         只输出整理后的文本本身,不要引号或代码块。"
    );
    if !cfg.system_extra.is_empty() {
        system.push('\n');
        system.push_str(&cfg.system_extra);
    }
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let body = serde_json::json!({
        "model": cfg.model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": text},
        ],
        "temperature": 0.3,
        "stream": false,
    });
    let mut req = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?
        .post(&url)
        .json(&body);
    if !cfg.api_key_env.is_empty() {
        if let Ok(key) = std::env::var(&cfg.api_key_env) {
            if !key.is_empty() {
                req = req.bearer_auth(key);
            }
        }
    }
    let resp = req.send()?;
    let status = resp.status();
    let json: serde_json::Value = resp
        .json()
        .map_err(|e| anyhow::anyhow!("cleanup endpoint returned non-json (HTTP {status}): {e}"))?;
    if !status.is_success() {
        bail!("cleanup endpoint HTTP {status}: {}", &json);
    }
    let content = json
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("cleanup endpoint returned no content"))?;
    // strip accidental code fences/quotes wrappers
    let cleaned = content
        .trim_matches(|c| c == '"' || c == '`')
        .trim_start_matches("```text")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim()
        .to_string();
    Ok(cleaned)
}
