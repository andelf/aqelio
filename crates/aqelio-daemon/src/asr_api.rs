//! OpenAI-compatible audio transcription, using the daemon's local recognizer.

use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use aqelio_core::config::{AsrApi, EngineProfile, LANGUAGES};
use axum::extract::{multipart::MultipartRejection, DefaultBodyLimit, Multipart, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::sync::{oneshot, Semaphore};

use crate::{app::App, asr::AsrSpec};

const MODEL: &str = "sensevoice-small-int8";
const KEY_ENV: &str = "AQELIO_ASR_API_KEY";
const MAX_FILE: usize = 25 * 1024 * 1024;
const MAX_BODY: usize = MAX_FILE + 64 * 1024;
const SAMPLE_RATE: usize = 16_000;
const MAX_SECONDS: usize = 600;

#[derive(Default)]
pub struct ApiServer(Mutex<ServerState>);

#[derive(Default)]
struct ServerState {
    running: Option<Running>,
    error: Option<String>,
}

struct Running {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl ApiServer {
    pub fn configure(&self, cfg: &AsrApi, app: Weak<App>) {
        let mut state = self.0.lock().unwrap();
        let address = SocketAddr::new(cfg.bind, cfg.port);
        if cfg.enabled
            && state
                .running
                .as_ref()
                .is_some_and(|server| server.address == address)
        {
            return;
        }
        if let Some(server) = state.running.take() {
            let _ = server.stop.send(());
            let _ = server.thread.join();
        }
        state.error = None;
        if cfg.enabled {
            match start(address, app) {
                Ok(server) => state.running = Some(server),
                Err(error) => {
                    tracing::warn!(%error, "ASR API could not start");
                    state.error = Some(error.to_string());
                }
            }
        }
    }

    pub fn status(&self) -> Value {
        let state = self.0.lock().unwrap();
        json!({
            "listening": state.running.is_some(),
            "address": state.running.as_ref().map(|server| server.address.to_string()),
            "error": state.error,
        })
    }
}

struct ApiState {
    app: Weak<App>,
    key: Option<String>,
    requests: Arc<Semaphore>,
}

fn start(address: SocketAddr, app: Weak<App>) -> Result<Running> {
    let key = std::env::var(KEY_ENV).ok().filter(|s| !s.is_empty());
    if key
        .as_ref()
        .is_some_and(|key| key.bytes().any(|c| !c.is_ascii_graphic()))
    {
        bail!("{KEY_ENV} must contain printable ASCII characters without whitespace");
    }
    if !address.ip().is_loopback() && key.is_none() {
        bail!("set {KEY_ENV} in the daemon environment to listen outside loopback");
    }
    let listener = TcpListener::bind(address).with_context(|| format!("listen on {address}"))?;
    listener.set_nonblocking(true)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (tx, rx) = oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("aqelio-asr-api".into())
        .spawn(move || {
            runtime.block_on(async {
                let router = Router::new()
                    .route("/v1/models", get(models))
                    .route("/v1/audio/transcriptions", post(transcribe))
                    .layer(DefaultBodyLimit::max(MAX_BODY))
                    .with_state(Arc::new(ApiState {
                        app,
                        key,
                        requests: Arc::new(Semaphore::new(1)),
                    }));
                let listener =
                    tokio::net::TcpListener::from_std(listener).expect("nonblocking TCP listener");
                tokio::select! {
                    _ = rx => {},
                    result = axum::serve(listener, router) => {
                        if let Err(error) = result { tracing::error!(%error, "ASR API stopped"); }
                    }
                }
            });
            runtime.shutdown_background();
        })?;
    tracing::info!(%address, "ASR API listening");
    Ok(Running {
        address,
        stop: tx,
        thread,
    })
}

struct ApiError(StatusCode, String);

impl ApiError {
    fn invalid(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let kind = match self.0 {
            StatusCode::UNAUTHORIZED => "authentication_error",
            StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
            code if code.is_server_error() => "server_error",
            _ => "invalid_request_error",
        };
        (
            self.0,
            Json(json!({"error":{"message":self.1,"type":kind,"param":null,"code":null}})),
        )
            .into_response()
    }
}

fn authorize(state: &ApiState, headers: &HeaderMap) -> Result<(), ApiError> {
    if let Some(key) = &state.key {
        let value = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let provided = value
            .and_then(|v| v.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
            .map(|(_, token)| token.as_bytes());
        if !provided.is_some_and(|token| bool::from(token.ct_eq(key.as_bytes()))) {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "A valid Bearer API key is required".into(),
            ));
        }
    }
    Ok(())
}

async fn models(
    State(state): State<Arc<ApiState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    Ok(Json(
        json!({"object":"list","data":[{"id":MODEL,"object":"model","created":0,"owned_by":"aqelio"}]}),
    ))
}

struct Upload {
    file: tempfile::NamedTempFile,
    demuxer: &'static str,
    language: Option<String>,
    text_response: bool,
}

fn demuxer(name: &str) -> Option<&'static str> {
    match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "wav" => Some("wav"),
        "mp3" | "mpga" | "mpeg" => Some("mp3"),
        "m4a" | "mp4" => Some("mov"),
        "webm" => Some("matroska"),
        "flac" => Some("flac"),
        "ogg" => Some("ogg"),
        _ => None,
    }
}

async fn read_upload(mut multipart: Multipart) -> Result<Upload, ApiError> {
    let (mut audio, mut model, mut language, mut format) = (None, None, None, None);
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError(e.status(), "Invalid multipart body".into()))?
    {
        match field.name() {
            Some("file") if audio.is_none() => {
                let demuxer = field
                    .file_name()
                    .and_then(demuxer)
                    .ok_or_else(|| ApiError::invalid("Unsupported audio file extension"))?;
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| ApiError(e.status(), "Could not read audio upload".into()))?;
                if data.len() > MAX_FILE {
                    return Err(ApiError(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Audio file exceeds 25 MiB".into(),
                    ));
                }
                if data.is_empty() {
                    return Err(ApiError::invalid("Audio file is empty"));
                }
                let file = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
                    let mut file = tempfile::NamedTempFile::new()?;
                    file.write_all(&data)?;
                    Ok(file)
                })
                .await
                .map_err(internal)?
                .map_err(internal)?;
                audio = Some((file, demuxer));
            }
            Some("model") if model.is_none() => model = Some(text_field(field).await?),
            Some("language") if language.is_none() => language = Some(text_field(field).await?),
            Some("response_format") if format.is_none() => format = Some(text_field(field).await?),
            Some(_) | None => {
                return Err(ApiError::invalid(
                    "Unsupported or duplicate multipart field",
                ))
            }
        }
    }
    let (file, demuxer) = audio.ok_or_else(|| ApiError::invalid("Missing file"))?;
    match model.as_deref() {
        Some(MODEL | "whisper-1") => {}
        Some(_) => {
            return Err(ApiError::invalid(format!(
                "Unknown model. Available model: {MODEL}"
            )))
        }
        None => return Err(ApiError::invalid("Missing model")),
    }
    if language
        .as_ref()
        .is_some_and(|lang| !LANGUAGES.iter().any(|(id, _)| *id == lang))
    {
        return Err(ApiError::invalid(
            "Unsupported language. Use auto, zh, en, ja, ko, or yue",
        ));
    }
    let text_response = match format.as_deref().unwrap_or("json") {
        "json" => false,
        "text" => true,
        _ => return Err(ApiError::invalid("response_format must be json or text")),
    };
    Ok(Upload {
        file,
        demuxer,
        language,
        text_response,
    })
}

async fn text_field(field: axum::extract::multipart::Field<'_>) -> Result<String, ApiError> {
    let value = field
        .text()
        .await
        .map_err(|e| ApiError(e.status(), "Invalid multipart field".into()))?;
    if value.len() > 100 {
        return Err(ApiError::invalid("Multipart text field is too long"));
    }
    Ok(value)
}

fn internal(error: impl std::fmt::Display) -> ApiError {
    tracing::warn!(%error, "ASR API request failed");
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Transcription failed; see the Aqelio daemon log".into(),
    )
}

async fn transcribe(
    State(state): State<Arc<ApiState>>,
    headers: HeaderMap,
    multipart: Result<Multipart, MultipartRejection>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers)?;
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > MAX_BODY as u64)
    {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Audio file exceeds 25 MiB".into(),
        ));
    }
    let permit = state.requests.clone().try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Another API transcription is in progress".into(),
        )
    })?;
    let multipart =
        multipart.map_err(|e| ApiError(e.status(), "Expected multipart/form-data".into()))?;
    let upload = tokio::time::timeout(Duration::from_secs(30), read_upload(multipart))
        .await
        .map_err(|_| ApiError(StatusCode::REQUEST_TIMEOUT, "Audio upload timed out".into()))??;
    let app = state
        .app
        .upgrade()
        .ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "Aqelio is stopping".into()))?;
    let text_response = upload.text_response;
    let text = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let samples = decode(&upload)?;
        let (profile, language) = {
            let settings = app.settings.lock().unwrap();
            let active = settings.active_profile();
            let local = if active.engine == "sherpa" {
                active
            } else {
                EngineProfile::default()
            };
            let language = upload.language.clone().unwrap_or_else(|| {
                if local.language.is_empty() {
                    settings.general.language.clone()
                } else {
                    local.language.clone()
                }
            });
            (local, language)
        };
        let mut spec = AsrSpec::from_profile(&profile, &language).map_err(internal)?;
        spec.language = language;
        app.asr
            .transcribe(spec, Arc::new(samples))
            .map_err(internal)
    })
    .await
    .map_err(internal)??;
    if text_response {
        Ok(text.into_response())
    } else {
        Ok(Json(json!({"text":text})).into_response())
    }
}

fn decode(upload: &Upload) -> Result<Vec<f32>, ApiError> {
    // Force a known media demuxer and accept input only from the uploaded FD.
    // In particular, URLs and external tracks cannot be opened by FFmpeg.
    let input = upload.file.reopen().map_err(internal)?;
    let ready = Command::new("timeout")
        .args([
            "--kill-after=1s",
            "20s",
            "ffmpeg",
            "-v",
            "error",
            "-nostdin",
            "-protocol_whitelist",
            "fd,pipe",
            "-f",
            upload.demuxer,
            "-i",
            "fd:",
            "-map",
            "0:a:0",
            "-t",
        ])
        .arg((MAX_SECONDS + 1).to_string())
        .args(["-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1"])
        .stdin(Stdio::from(input))
        .stderr(Stdio::null())
        .output()
        .map_err(internal)?;
    if ready.status.code() == Some(127) {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "Install ffmpeg on the Aqelio host".into(),
        ));
    }
    if !ready.status.success() || ready.stdout.is_empty() {
        return Err(ApiError::invalid("Could not decode the audio file"));
    }
    if ready.stdout.len() / 2 > MAX_SECONDS * SAMPLE_RATE {
        return Err(ApiError::invalid("Audio exceeds 10 minutes"));
    }
    Ok(ready
        .stdout
        .chunks_exact(2)
        .map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0)
        .collect())
}
