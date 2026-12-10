//! Adapter de Ollama (P22.A1, ADR-0026 §3): modelos locales servidos por la API HTTP de
//! Ollama (`http://127.0.0.1:11434`) a través del subcomando oculto `symphony ollama-chat`.
//!
//! - El executor de Symphony lanza procesos (`ProcessSpec`). `spawn_spec` y `resume_spec`
//!   invocan `symphony ollama-chat --model <m> [--image <ruta>]... --session <archivo>`.
//! - El puente lee el prompt por stdin, consulta `/api/chat` con `stream: true`, envía imágenes
//!   en base64 en `messages[].images`, guarda el historial en el JSON de `--session` y emite
//!   una línea NDJSON por fragmento.
//! - Alcance P22: chat y tareas sin herramientas (tools para Ollama queda para P23).

pub mod http;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use symphony_adapter_common::{
    AdapterError, AgentEvent, AuthStatus, Detection, ModelInfo, ProcessSpec, ProviderAdapter,
    ProviderError, ResumeRequest, SpawnRequest, attachments_as_text, find_on_path, has_token,
    is_internal_env, json_str, looks_like_error, parse_retry_after_ms,
};
use symphony_core::{Attachment, AttachmentKind, FailureType, SessionId};

/// Tiempo máximo de espera para `detect` (`/api/version`) y `list_models` (`/api/tags`).
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Tipo de línea de control emitida por `symphony ollama-chat` para reportar la ruta de sesión.
pub const SESSION_EVENT_TYPE: &str = "symphony_session";

#[derive(Debug, Default, Clone)]
pub struct OllamaAdapter;

/// ID canónico `ollama/<modelo>` sin barras adicionales en el nombre del modelo.
pub fn canonical_id(cli_model: &str) -> String {
    format!("ollama/{}", cli_model.replace('/', ":"))
}

/// Parsea el cuerpo JSON de `GET /api/tags` en la lista de modelos disponibles.
pub fn parse_tags(body: &[u8]) -> Vec<ModelInfo> {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let Some(models) = v.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out: Vec<ModelInfo> = Vec::new();
    for item in models {
        let name = json_str(item, "name")
            .or_else(|| json_str(item, "model"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(name) = name else {
            continue;
        };
        if out.iter().any(|m| m.cli_model_id == name) {
            continue;
        }
        out.push(ModelInfo {
            id: canonical_id(&name),
            display_name: format!("Ollama · {name}"),
            cli_model_id: name,
        });
    }
    out
}

/// Parsea el cuerpo JSON de `GET /api/version` y devuelve la cadena de versión.
pub fn parse_version(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    json_str(&v, "version")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Detecta Ollama consultando `GET /api/version` en una dirección loopback explícita.
pub fn detect_at(addr: SocketAddr) -> Result<Detection, AdapterError> {
    let (status, body) = match http::get_json(addr, "/api/version", PROBE_TIMEOUT) {
        Ok(res) => res,
        Err(http::OllamaHttpError::Connect(_) | http::OllamaHttpError::Io(_)) => {
            return Err(AdapterError::NotInstalled("ollama".into()));
        }
        Err(e) => return Err(AdapterError::Invalid(e.to_string())),
    };
    if status != 200 {
        return Err(AdapterError::Invalid(format!(
            "Ollama `/api/version` respondió HTTP {status}"
        )));
    }
    let version = parse_version(&body).ok_or_else(|| {
        AdapterError::Invalid("Ollama `/api/version` no devolvió el campo `version`".into())
    })?;
    let cli_path =
        find_on_path("ollama").unwrap_or_else(|| PathBuf::from(format!("http://{addr}")));
    Ok(Detection { cli_path, version })
}

/// Lista los modelos instalados consultando `GET /api/tags` en una dirección loopback explícita.
pub fn list_models_at(addr: SocketAddr) -> Vec<ModelInfo> {
    match http::get_json(addr, "/api/tags", PROBE_TIMEOUT) {
        Ok((200, body)) => parse_tags(&body),
        _ => Vec::new(),
    }
}

/// Binario `symphony` que ejecuta el puente `ollama-chat`: primero el del hook, luego el `PATH`.
fn symphony_binary(req: &SpawnRequest) -> PathBuf {
    req.hook
        .as_ref()
        .map(|h| h.program.clone())
        .or_else(|| find_on_path("symphony"))
        .unwrap_or_else(|| PathBuf::from(format!("symphony{}", std::env::consts::EXE_SUFFIX)))
}

fn sanitize_session_name(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        SessionId::new().to_string()
    } else {
        clean
    }
}

fn sessions_dir(req: &SpawnRequest) -> PathBuf {
    req.env
        .iter()
        .find(|(k, _)| k == "SYMPHONY_HOME")
        .map(|(_, v)| PathBuf::from(v))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::env::temp_dir().join("symphony"))
        .join("ollama-sessions")
}

/// Ruta del archivo JSON de historial fuera del worktree del agente (CONSTRAINTS A12).
fn session_file_for_spawn(req: &SpawnRequest) -> PathBuf {
    let raw_id = req
        .session_id
        .clone()
        .or_else(|| {
            req.env
                .iter()
                .find(|(k, _)| k == "SYMPHONY_AGENT_ID")
                .map(|(_, v)| v.clone())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| SessionId::new().to_string());
    sessions_dir(req).join(format!("{}.json", sanitize_session_name(&raw_id)))
}

fn session_file_for_resume(cli_session_id: &str, req: &SpawnRequest) -> PathBuf {
    let trimmed = cli_session_id.trim();
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.ends_with(".json") {
        PathBuf::from(trimmed)
    } else {
        sessions_dir(req).join(format!("{}.json", sanitize_session_name(trimmed)))
    }
}

impl OllamaAdapter {
    fn build_spec(&self, req: &SpawnRequest, session: PathBuf) -> ProcessSpec {
        let mut spec = ProcessSpec::new(symphony_binary(req))
            .arg("ollama-chat")
            .args(["--model", &req.model])
            .cwd(&req.worktree)
            .with_stdin();
        for a in &req.attachments {
            if a.kind == AttachmentKind::Image {
                spec = spec.arg("--image").arg(&a.path);
            }
        }
        spec = spec.arg("--session").arg(session);
        for (k, v) in &req.env {
            if !is_internal_env(k) {
                spec = spec.env(k, v);
            }
        }
        spec
    }

    fn classify_error_event(&self, text: &str, status: Option<u64>) -> ProviderError {
        let combined = match status {
            Some(code) => format!("HTTP {code}: {text}"),
            None => text.to_string(),
        };
        self.parse_error(&combined)
            .unwrap_or_else(|| ProviderError {
                failure_type: FailureType::ProviderError,
                raw_code: status
                    .map(|c| c.to_string())
                    .or_else(|| Some("ollama_error".into())),
                message: symphony_core::redact(&combined).chars().take(500).collect(),
                retry_after_ms: parse_retry_after_ms(&combined),
                resets_at: None,
                transient: false,
            })
    }
}

impl ProviderAdapter for OllamaAdapter {
    fn provider_id(&self) -> &'static str {
        "ollama"
    }

    fn display_name(&self) -> &'static str {
        "Ollama"
    }

    fn cli_name(&self) -> &'static str {
        "ollama"
    }

    fn detect(&self) -> Result<Detection, AdapterError> {
        let addr = http::resolve_host(None).map_err(|e| AdapterError::Invalid(e.to_string()))?;
        detect_at(addr)
    }

    fn auth_status(&self) -> AuthStatus {
        AuthStatus::Ok
    }

    fn list_models(&self) -> Vec<ModelInfo> {
        http::resolve_host(None)
            .map(list_models_at)
            .unwrap_or_default()
    }

    fn supports_hooks(&self) -> bool {
        false
    }

    fn hooks_can_hold(&self) -> Option<bool> {
        None
    }

    fn spawn_spec(&self, req: &SpawnRequest) -> Result<ProcessSpec, AdapterError> {
        if req.model.trim().is_empty() {
            return Err(AdapterError::Invalid(
                "falta el nombre del modelo de Ollama".into(),
            ));
        }
        let session = session_file_for_spawn(req);
        Ok(self.build_spec(req, session))
    }

    fn resume_spec(&self, req: &ResumeRequest) -> Result<ProcessSpec, AdapterError> {
        if req.spawn.model.trim().is_empty() {
            return Err(AdapterError::Invalid(
                "falta el nombre del modelo de Ollama".into(),
            ));
        }
        let session = session_file_for_resume(&req.cli_session_id, &req.spawn);
        Ok(self.build_spec(&req.spawn, session))
    }

    fn attach_spec(
        &self,
        _cli_session_id: &str,
        model: &str,
        worktree: &Path,
    ) -> Result<ProcessSpec, AdapterError> {
        let bin =
            find_on_path("ollama").ok_or_else(|| AdapterError::NotInstalled("ollama".into()))?;
        Ok(ProcessSpec::new(bin).args(["run", model]).cwd(worktree))
    }

    /// Las imágenes van nativas por `--image` hacia `messages[].images`; documentos y otros
    /// adjuntos quedan citados en el prompt con `attachments_as_text`.
    fn frame_attachments(&self, prompt: &str, attachments: &[Attachment]) -> String {
        let non_images: Vec<Attachment> = attachments
            .iter()
            .filter(|a| a.kind != AttachmentKind::Image)
            .cloned()
            .collect();
        attachments_as_text(prompt, &non_images)
    }

    fn encode_prompt(&self, prompt: &str) -> Vec<u8> {
        prompt.as_bytes().to_vec()
    }

    fn close_stdin_after_prompt(&self) -> bool {
        true
    }

    fn encode_user_message(&self, _text: &str) -> Option<Vec<u8>> {
        None
    }

    fn parse_stream_line(&self, line: &str) -> Vec<AgentEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        if !v.is_object() {
            return Vec::new();
        }
        // Evento inicial del puente `symphony ollama-chat` con la ruta de sesión.
        if v.get("type").and_then(Value::as_str) == Some(SESSION_EVENT_TYPE) {
            return vec![AgentEvent::SessionStarted {
                cli_session_id: json_str(&v, "session"),
                model: json_str(&v, "model"),
            }];
        }
        // Error directo de Ollama (`{"error":"..."}`) o del puente (`{"error":"...","status":404}`).
        if let Some(err) = json_str(&v, "error").filter(|s| !s.trim().is_empty()) {
            let status = v.get("status").and_then(Value::as_u64);
            return vec![AgentEvent::ProviderError(
                self.classify_error_event(&err, status),
            )];
        }
        // Fragmentos de `/api/chat`: siempre llevan `done` booleano.
        let Some(done) = v.get("done").and_then(Value::as_bool) else {
            return Vec::new();
        };
        let content = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !done {
            return (!content.is_empty())
                .then(|| AgentEvent::AssistantDelta {
                    text: content.to_string(),
                })
                .into_iter()
                .collect();
        }
        let mut out = Vec::new();
        if !content.trim().is_empty() {
            out.push(AgentEvent::AssistantText {
                text: content.to_string(),
            });
        }
        let prompt_tokens = v.get("prompt_eval_count").and_then(Value::as_u64);
        let eval_tokens = v.get("eval_count").and_then(Value::as_u64);
        if prompt_tokens.is_some() || eval_tokens.is_some() {
            let total = prompt_tokens
                .unwrap_or(0)
                .saturating_add(eval_tokens.unwrap_or(0));
            if total > 0 {
                out.push(AgentEvent::TurnUsage {
                    context_tokens: total,
                });
            }
        }
        out.push(AgentEvent::TurnFinished {
            last_message: (!content.trim().is_empty()).then(|| content.to_string()),
        });
        out
    }

    fn parse_stderr_line(&self, line: &str) -> Vec<AgentEvent> {
        if !looks_like_error(line) {
            return Vec::new();
        }
        self.parse_error(line)
            .map(|e| vec![AgentEvent::ProviderError(e)])
            .unwrap_or_default()
    }

    fn parse_hook(&self, _payload: &Value) -> Vec<AgentEvent> {
        Vec::new()
    }

    fn parse_error(&self, text: &str) -> Option<ProviderError> {
        let lower = text.to_lowercase();
        let (failure_type, code, transient) = if has_token(&lower, "404")
            || (lower.contains("model") && lower.contains("not found"))
            || lower.contains("pull model")
            || lower.contains("try pulling")
        {
            (FailureType::ModelUnavailable, "model_not_found", false)
        } else if lower.contains("more system memory")
            || lower.contains("not enough memory")
            || lower.contains("out of memory")
            || lower.contains("insufficient memory")
            || lower.contains("unable to allocate")
            || lower.contains("failed to allocate")
            || has_token(&lower, "oom")
        {
            (FailureType::ProviderError, "out_of_memory", false)
        } else if lower.contains("connection refused")
            || lower.contains("connection reset")
            || lower.contains("timed out")
            || lower.contains("broken pipe")
            || lower.contains("no se pudo conectar")
        {
            (FailureType::Network, "connection_error", true)
        } else {
            return None;
        };
        Some(ProviderError {
            failure_type,
            raw_code: Some(code.into()),
            message: symphony_core::redact(text).chars().take(500).collect(),
            retry_after_ms: parse_retry_after_ms(text),
            resets_at: None,
            transient,
        })
    }
}

pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/ollama")
}
