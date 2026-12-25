//! `symphony ollama-chat`: puente HTTP síncrono contra Ollama local (ADR-0026 §3).
//!
//! Lee el prompt por stdin hasta EOF, carga/persiste el historial de la conversación en el archivo
//! JSON de `--session`, codifica las imágenes `--image` en base64 hacia `messages[].images`, hace
//! `POST /api/chat` con `stream: true` sobre `TcpStream` crudo e imprime una línea NDJSON por
//! fragmento en stdout para que `OllamaAdapter::parse_stream_line` la convierta en `AgentEvent`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use miette::IntoDiagnostic;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use symphony_adapter_ollama::SESSION_EVENT_TYPE;
use symphony_adapter_ollama::http::{
    OllamaHttpError, encode_image_base64, post_ndjson_stream, resolve_host,
};

const MAX_PROMPT_BYTES: u64 = 16 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Un modelo local en CPU puede tardar varios minutos en cargarse a RAM antes del primer token.
const READ_TIMEOUT: Duration = Duration::from_secs(300);

pub struct Options {
    pub model: String,
    pub images: Vec<PathBuf>,
    pub session: Option<PathBuf>,
    pub host: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SessionFile {
    #[serde(default)]
    model: String,
    #[serde(default)]
    messages: Vec<ChatMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChatMessage {
    role: String,
    content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<String>,
}

fn write_json_line(out: &mut impl Write, value: &Value) -> std::io::Result<()> {
    serde_json::to_writer(&mut *out, value).map_err(std::io::Error::other)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn write_raw_line(out: &mut impl Write, line: &str) -> std::io::Result<()> {
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}

fn emit_error_line(out: &mut impl Write, message: &str, status: Option<u16>) {
    let payload = match status {
        Some(code) => json!({ "error": message, "status": code }),
        None => json!({ "error": message }),
    };
    let _ = write_json_line(out, &payload);
}

fn load_session(path: &Path) -> miette::Result<SessionFile> {
    if !path.exists() {
        return Ok(SessionFile::default());
    }
    let raw = std::fs::read_to_string(path).into_diagnostic()?;
    serde_json::from_str(&raw).into_diagnostic()
}

fn save_session(path: &Path, session: &SessionFile) -> miette::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).into_diagnostic()?;
    }
    let bytes = serde_json::to_vec_pretty(session).into_diagnostic()?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).into_diagnostic()?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).into_diagnostic();
    }
    Ok(())
}

fn extract_error_message(body: &str, status: u16) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(msg) = v.get("error").and_then(Value::as_str)
        && !msg.trim().is_empty()
    {
        return msg.trim().to_string();
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        format!("HTTP {status}")
    } else {
        trimmed.to_string()
    }
}

pub fn run(opts: Options) -> miette::Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    if opts.model.trim().is_empty() {
        emit_error_line(&mut out, "falta el modelo de Ollama (--model)", None);
        return Err(miette::miette!("falta el modelo de Ollama (--model)"));
    }

    let addr = match resolve_host(opts.host.as_deref()) {
        Ok(addr) => addr,
        Err(e) => {
            emit_error_line(&mut out, &e.to_string(), None);
            return Err(miette::miette!("{e}"));
        }
    };

    let mut prompt = String::new();
    std::io::stdin()
        .take(MAX_PROMPT_BYTES)
        .read_to_string(&mut prompt)
        .into_diagnostic()?;

    if prompt.is_empty() && opts.images.is_empty() {
        emit_error_line(&mut out, "prompt vacío en stdin", None);
        return Err(miette::miette!("prompt vacío en stdin"));
    }

    let mut encoded_images = Vec::with_capacity(opts.images.len());
    for img in &opts.images {
        match encode_image_base64(img) {
            Ok(b64) => encoded_images.push(b64),
            Err(e) => {
                let msg = format!("no se pudo leer la imagen `{}`: {e}", img.display());
                emit_error_line(&mut out, &msg, None);
                return Err(miette::miette!("{msg}"));
            }
        }
    }

    let mut session = match opts.session.as_deref() {
        Some(path) => match load_session(path) {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("no se pudo leer la sesión `{}`: {e}", path.display());
                emit_error_line(&mut out, &msg, None);
                return Err(miette::miette!("{msg}"));
            }
        },
        None => SessionFile::default(),
    };

    if let Some(path) = &opts.session {
        let header = json!({
            "type": SESSION_EVENT_TYPE,
            "session": path.to_string_lossy(),
            "model": opts.model,
        });
        write_json_line(&mut out, &header).into_diagnostic()?;
    }

    session.model = opts.model.clone();
    session.messages.push(ChatMessage {
        role: "user".into(),
        content: prompt,
        images: encoded_images,
    });

    let body = serde_json::to_vec(&json!({
        "model": opts.model,
        "messages": session.messages,
        "stream": true,
    }))
    .into_diagnostic()?;

    let mut assistant_reply = String::new();
    let mut saw_done = false;
    let mut stream_error: Option<String> = None;

    let res = post_ndjson_stream(
        addr,
        "/api/chat",
        &body,
        CONNECT_TIMEOUT,
        READ_TIMEOUT,
        |line| {
            let Ok(mut v) = serde_json::from_str::<Value>(line) else {
                return Ok(());
            };
            if let Some(err) = v.get("error").and_then(Value::as_str) {
                stream_error = Some(err.to_string());
                return write_raw_line(&mut out, line);
            }
            match v.get("done").and_then(Value::as_bool) {
                Some(false) => {
                    if let Some(chunk) = v
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_str)
                    {
                        assistant_reply.push_str(chunk);
                    }
                    write_raw_line(&mut out, line)
                }
                Some(true) => {
                    saw_done = true;
                    let tail = v
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !tail.is_empty() {
                        assistant_reply.push_str(tail);
                    }
                    if !assistant_reply.is_empty() && tail.is_empty() {
                        v["message"] = json!({
                            "role": "assistant",
                            "content": assistant_reply,
                        });
                        write_json_line(&mut out, &v)
                    } else {
                        write_raw_line(&mut out, line)
                    }
                }
                None => write_raw_line(&mut out, line),
            }
        },
    );

    if let Err(err) = res {
        match err {
            OllamaHttpError::HttpStatus { status, body } => {
                let msg = extract_error_message(&body, status);
                emit_error_line(&mut out, &msg, Some(status));
                return Err(miette::miette!("Ollama respondió HTTP {status}: {msg}"));
            }
            other => {
                let msg = other.to_string();
                emit_error_line(&mut out, &msg, None);
                return Err(miette::miette!("{msg}"));
            }
        }
    }

    if let Some(err) = stream_error {
        return Err(miette::miette!("Ollama devolvió un error: {err}"));
    }

    if saw_done && let Some(path) = opts.session.as_deref() {
        session.messages.push(ChatMessage {
            role: "assistant".into(),
            content: assistant_reply,
            images: Vec::new(),
        });
        save_session(path, &session)?;
    }

    Ok(())
}
