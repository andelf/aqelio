//! `engine = "http"`: transcribe via any OpenAI-compatible
//! `/audio/transcriptions` endpoint (Groq whisper-large-v3, OpenRouter,
//! a local vLLM/whisper.cpp server…). This is the "custom models" escape
//! hatch Superwhisper refuses to offer.

use anyhow::{bail, Context, Result};
use serde_json::Value;

use aqelio_core::config::EngineProfile;
use aqelio_core::wav;

/// samples: f32 mono at 16 kHz.
pub fn transcribe(
    profile: &EngineProfile,
    samples_16k: &[f32],
    language: &str,
) -> Result<String> {
    if profile.base_url.trim().is_empty() || profile.model.trim().is_empty() {
        bail!("engine profile needs baseUrl + model for engine=http");
    }
    // serialize the utterance to a 16-bit wav (what these endpoints expect)
    let tmp = std::env::temp_dir().join(format!(
        "aqelio-http-{}-{}.wav",
        std::process::id(),
        chronoish_nanos()
    ));
    wav::save_wav(&tmp, samples_16k, 16_000)?;
    let bytes = std::fs::read(&tmp).context("read temp wav")?;
    let _ = std::fs::remove_file(&tmp);

    let url = format!(
        "{}/audio/transcriptions",
        profile.base_url.trim_end_matches('/')
    );
    let part = reqwest::blocking::multipart::Part::bytes(bytes)
        .file_name("audio.wav")
        .mime_str("audio/wav")?;
    let mut form = reqwest::blocking::multipart::Form::new()
        .part("file", part)
        .text("model", profile.model.clone());
    if !language.is_empty() && language != "auto" {
        form = form.text("language", language.to_string());
    }

    let mut req = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()?
        .post(&url)
        .multipart(form);
    if !profile.api_key_env.is_empty() {
        match std::env::var(&profile.api_key_env) {
            Ok(key) if !key.is_empty() => req = req.bearer_auth(key),
            Ok(_) => bail!("env {} is empty", profile.api_key_env),
            Err(_) => bail!("env {} not set (apiKeyEnv)", profile.api_key_env),
        }
    }
    let resp = req.send().with_context(|| format!("POST {url}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .map_err(|e| anyhow::anyhow!("HTTP {status} non-json from {url}: {e}"))?;
    if !status.is_success() {
        bail!("HTTP {status} from {url}: {body}");
    }
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .with_context(|| format!("no 'text' field in response: {body}"))?;
    Ok(text.to_string())
}

fn chronoish_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// minimal OpenAI-shaped server: reads the full request (headers + body
    /// per content-length), asserts multipart arrived, returns `response`.
    fn fake_endpoint(response: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
        fake_endpoint_status("200 OK", response)
    }

    fn fake_endpoint_status(status: &'static str, response: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 8192];
            // 1. read until end of headers
            let head_end = loop {
                let n = sock.read(&mut chunk).unwrap();
                if n == 0 {
                    break buf.len();
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break p + 4;
                }
            };
            // 2. read body up to content-length
            let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
            let clen: usize = head
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse().ok())
                })
                .unwrap_or(0);
            while buf.len() < head_end + clen {
                let n = sock.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            // send the whole request (headers + multipart body) lowercased so
            // the caller can assert on field names that live in the body
            let req = String::from_utf8_lossy(&buf).to_lowercase();
            let _ = tx.send(req);
            let body = response;
            let _ = write!(
                sock,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.flush();
        });
        (format!("http://127.0.0.1:{port}/v1"), rx)
    }

    fn profile(base_url: String) -> EngineProfile {
        EngineProfile {
            engine: "http".into(),
            model: "whisper-large-v3".into(),
            base_url,
            ..Default::default()
        }
    }

    #[test]
    fn roundtrip_posts_multipart_and_parses_text() {
        let (base, rx) = fake_endpoint(r#"{"text":"你好 world"}"#);
        let samples = vec![0.01f32; 16_000]; // 1 s
        let out = transcribe(&profile(base), &samples, "zh").unwrap();
        assert_eq!(out, "你好 world");
        let req = rx.recv().unwrap();
        assert!(req.contains("multipart/form-data"));
        assert!(req.contains("name=\"file\""));
        assert!(req.contains("audio.wav"));
        assert!(req.contains("name=\"model\""));
        assert!(req.contains("whisper-large-v3"));
        assert!(req.contains("name=\"language\""));
    }

    #[test]
    fn auto_language_omits_field() {
        let (base, rx) = fake_endpoint(r#"{"text":"x"}"#);
        transcribe(&profile(base), &[0.0f32; 8000], "auto").unwrap();
        let req = rx.recv().unwrap();
        assert!(!req.contains("name=\"language\""));
    }

    #[test]
    fn http_error_surfaces() {
        let (base, _rx) = fake_endpoint_status("400 Bad Request", r#"{"error":{"message":"bad model"}}"#);
        let err = transcribe(&profile(base), &[0.0f32; 8000], "en").unwrap_err();
        assert!(format!("{err:#}").contains("bad model"), "{err:#}");
    }
}
