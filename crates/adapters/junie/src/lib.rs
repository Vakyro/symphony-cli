//! Adapter de Junie CLI de JetBrains (`docs/adapters/junie.md`, P22.A2, ADR-0026).
//!
//! - Turno headless: `junie --skip-update-check --disable-plan-mode --input-format=json
//!   --output-format=json-stream --project=<worktree> [--model=<id>]`, prompt por stdin en formato
//!   JSON (`{"task":"..."}`) hasta EOF.
//! - Salida NDJSON por stdout: `session` (trae `sessionId`), `step` (acciones intermedias y
//!   `TASK RESULT`), `result` (respuesta final, `changes`, `llmUsage` y `status`) y, de forma
//!   defensiva, `error`. En stderr imprime una línea informativa de archivo de log que se ignora.
//! - Reanudación: `--session-id=<session-id>` en headless y `--session-id=<id> --resume` en
//!   `attach`. Junie asigna el id en el primer evento `session`.
//! - Modelos: `default` (configurado en Junie), `junie-lite` (tier gratuito incluido como respaldo
//!   seguro) y el catálogo devuelto por `junie list-models` en JSON con caché local no bloqueante.
//! - Adjuntos: Junie CLI headless no tiene flag de adjuntos, por lo que conserva el
//!   `frame_attachments` por omisión (`attachments_as_text`, ADR-0026).
//! - Credenciales: nunca se leen (`AuthStatus::Unknown`, CONSTRAINTS A9).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use symphony_adapter_common::{
    AdapterError, AgentEvent, AuthStatus, Detection, ModelInfo, ProcessSpec, ProviderAdapter,
    ProviderError, ResumeRequest, SpawnRequest, ToolKind, find_on_path, has_token, json_str,
    looks_like_error, parse_retry_after_ms,
};
use symphony_core::FailureType;

/// Sin `--model`: Junie usa el modelo que tenga configurado como predeterminado.
const DEFAULT_MODEL: &str = "default";
/// Tier gratuito de Junie incluido como respaldo seguro cuando aún no hay caché de `list-models`.
const JUNIE_LITE_MODEL: &str = "junie-lite";
/// Prefijo canónico del proveedor en Symphony.
const OWN_PROVIDER: &str = "junie";
/// Tope defensivo de modelos listados.
const MODELS_MAX: usize = 200;

/// Vigencia de la lista cacheada de `junie list-models`.
const MODELS_TTL: Duration = Duration::from_secs(24 * 3600);
/// Tiempo tras el cual una consulta en segundo plano de `list-models` ya debería haber terminado.
const MODELS_SETTLE: Duration = Duration::from_secs(30);
/// Tiempo tras el cual un `.tmp` huérfano se descarta.
const MODELS_STALE: Duration = Duration::from_secs(600);

/// Adapter estándar de Junie registrado en el daemon (`Box::new(JunieAdapter)`).
///
/// Delega en [`JunieClient::default()`] para mantener compatibilidad sin campos con
/// `crates/daemon/src/providers.rs`. Para pruebas con rutas inyectadas, usar [`JunieClient`].
#[derive(Debug, Default, Clone)]
pub struct JunieAdapter;

/// Implementación configurable del adapter de Junie (binario, caché de modelos y `JUNIE_DATA`).
#[derive(Debug, Default, Clone)]
pub struct JunieClient {
    /// Ruta explícita al ejecutable de Junie (si es `None`, se resuelve en disco y `PATH`).
    pub binary: Option<PathBuf>,
    /// Archivo de caché para `junie list-models` (`None` = `~/.symphony/cache/junie-models.json`).
    pub models_cache: Option<PathBuf>,
    /// Directorio de datos del instalador (`None` = `%JUNIE_DATA%` o `~/.local/share/junie`).
    pub data_dir: Option<PathBuf>,
}

/// Convierte un id de modelo de Junie en id canónico de Symphony con una sola barra `/`.
pub fn canonical_id(cli_model: &str) -> String {
    match cli_model.split_once('/') {
        Some((OWN_PROVIDER, model)) => format!("{OWN_PROVIDER}/{model}"),
        Some((provider, model)) => format!("{OWN_PROVIDER}/{provider}:{model}"),
        None => format!("{OWN_PROVIDER}/{cli_model}"),
    }
}

/// Parsea el JSON devuelto por `junie list-models` en entradas [`ModelInfo`].
pub fn parse_models(text: &str) -> Vec<ModelInfo> {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(items) = v.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out: Vec<ModelInfo> = Vec::new();
    for item in items {
        let Some(raw_id) = json_str(item, "id") else {
            continue;
        };
        let id = raw_id.trim();
        if id.is_empty()
            || id == DEFAULT_MODEL
            || id.contains(char::is_whitespace)
            || out.iter().any(|m| m.cli_model_id == id)
        {
            continue;
        }
        let display_name = json_str(item, "displayName")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| format!("Junie · {s}"))
            .unwrap_or_else(|| format!("Junie · {id}"));
        out.push(ModelInfo {
            id: canonical_id(id),
            cli_model_id: id.to_string(),
            display_name,
        });
        if out.len() == MODELS_MAX {
            break;
        }
    }
    out
}

/// Extrae la versión desde la salida de `junie --version` (`Junie version: 26.12.1 (4289.3)`).
pub fn parse_version_output(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let stripped = line
        .strip_prefix("Junie version:")
        .or_else(|| line.strip_prefix("junie version:"))
        .unwrap_or(line)
        .trim();
    (!stripped.is_empty()).then(|| stripped.to_string())
}

/// Resuelve el binario nativo dentro de un directorio de instalación de Junie
/// (`<data_dir>/current` → `<data_dir>/versions/<ver>/junie/junie[.exe]`).
pub fn find_in_data_dir(data_dir: &Path) -> Option<PathBuf> {
    let ver = std::fs::read_to_string(data_dir.join("current")).ok()?;
    let ver = ver.trim();
    if ver.is_empty() || ver.contains(['/', '\\']) || ver.contains("..") {
        return None;
    }
    let root = data_dir.join("versions").join(ver).join("junie");
    let direct = root.join(format!("junie{}", std::env::consts::EXE_SUFFIX));
    if direct.is_file() {
        return Some(direct);
    }
    let unix_bin = root.join("bin").join("junie");
    unix_bin.is_file().then_some(unix_bin)
}

/// Lee la versión activa desde la estructura `<data_dir>/versions/<ver>/junie/junie[.exe]` sin
/// arrancar la JVM de Junie.
pub fn version_from_install(binary: &Path) -> Option<String> {
    let parent = binary.parent()?;
    // Soporta tanto `versions/<ver>/junie/junie.exe` como `versions/<ver>/junie/bin/junie`.
    let junie_dir = if parent
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
    {
        parent.parent()?
    } else {
        parent
    };
    if !junie_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("junie"))
    {
        return None;
    }
    let ver_dir = junie_dir.parent()?;
    let ver_name = ver_dir.file_name()?.to_str()?;
    let versions_dir = ver_dir.parent()?;
    if !versions_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("versions"))
    {
        return None;
    }
    let data_dir = versions_dir.parent()?;
    let current = std::fs::read_to_string(data_dir.join("current")).ok()?;
    let current = current.trim();
    (!ver_name.is_empty() && current == ver_name).then(|| ver_name.to_string())
}

fn default_data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("JUNIE_DATA").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::home_dir().map(|h| h.join(".local").join("share").join("junie"))
}

fn default_models_cache() -> Option<PathBuf> {
    std::env::home_dir().map(|h| h.join(".symphony/cache/junie-models.json"))
}

/// Busca el ejecutable de Junie prefiriendo el binario nativo en `JUNIE_DATA` antes que el shim.
fn find_junie(data_dir_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = data_dir_override
        .map(Path::to_path_buf)
        .or_else(default_data_dir)
        && let Some(native) = find_in_data_dir(&dir)
    {
        return Some(native);
    }
    find_on_path("junie")
}

/// Lee el caché de `junie list-models` sin bloquear el arranque del daemon.
/// Si falta o venció, lanza `<binary> list-models` en segundo plano escribiendo a `<cache>.tmp`
/// y lo promueve en una llamada posterior cuando contiene JSON válido.
fn cached_list_models(binary: &Path, path: &Path) -> Vec<ModelInfo> {
    let tmp = path.with_extension("tmp");
    let age = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
    };
    if age(&tmp).is_some_and(|a| a > MODELS_SETTLE) {
        if std::fs::read_to_string(&tmp).is_ok_and(|t| !parse_models(&t).is_empty()) {
            let _ = std::fs::rename(&tmp, path);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    if age(path).is_none_or(|a| a > MODELS_TTL) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if age(&tmp).is_some_and(|a| a > MODELS_STALE) {
            let _ = std::fs::remove_file(&tmp);
        }
        if let Ok(out) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            let started = Command::new(binary)
                .arg("list-models")
                .stdin(Stdio::null())
                .stdout(Stdio::from(out))
                .stderr(Stdio::null())
                .spawn();
            if started.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
    std::fs::read_to_string(path)
        .ok()
        .map(|t| parse_models(&t))
        .unwrap_or_default()
}

fn step_tool_kind(name: &str) -> ToolKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("command")
        || lower.contains("terminal")
        || lower.contains("shell")
        || lower.contains("bash")
    {
        ToolKind::Command
    } else if lower.contains("edit")
        || lower.contains("write")
        || lower.contains("patch")
        || lower.contains("create file")
        || lower.contains("modify")
    {
        ToolKind::Edit
    } else {
        ToolKind::Other
    }
}

fn step_events(v: &Value) -> Vec<AgentEvent> {
    let Some(name) = json_str(v, "name").map(|s| s.trim().to_string()) else {
        return Vec::new();
    };
    if name.is_empty() || name.eq_ignore_ascii_case("TASK RESULT") {
        return Vec::new();
    }
    let kind = step_tool_kind(&name);
    let details = json_str(v, "details").filter(|s| !s.trim().is_empty());
    let ok = !matches!(
        v.get("status").and_then(Value::as_str),
        Some("error" | "failed" | "failure")
    );
    let command = (kind == ToolKind::Command)
        .then(|| details.clone())
        .flatten();
    let mut out = vec![AgentEvent::ToolRequested {
        tool_use_id: None,
        tool: name.clone(),
        kind,
        command,
    }];
    if ok
        && kind == ToolKind::Edit
        && let Some(path) = json_str(v, "path")
            .or_else(|| json_str(v, "filePath"))
            .filter(|p| !p.trim().is_empty())
    {
        out.push(AgentEvent::FileModified {
            tool: name.clone(),
            path: Some(path),
        });
    }
    out.push(AgentEvent::ToolFinished {
        tool_use_id: None,
        tool: name,
        kind,
        ok,
        exit_code: None,
    });
    out
}

/// Tokens totales leídos en `result.llmUsage` (entrada + lecturas/escrituras de caché).
fn usage_context_tokens(usage: &Value) -> Option<u64> {
    let entries = usage.as_array()?;
    let mut total: u64 = 0;
    for item in entries {
        let input = item["inputTokens"].as_u64().unwrap_or(0);
        let cache_in = item["cacheInputTokens"].as_u64().unwrap_or(0);
        let cache_create = item["cacheCreateTokens"].as_u64().unwrap_or(0);
        total = total
            .saturating_add(input)
            .saturating_add(cache_in)
            .saturating_add(cache_create);
    }
    (total > 0).then_some(total)
}

fn change_path(item: &Value) -> Option<String> {
    match item {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Object(_) => ["path", "filePath", "file", "newPath", "relativePath"]
            .iter()
            .find_map(|k| json_str(item, k))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

fn extract_error_text(v: &Value) -> Option<(String, String)> {
    let err = v.get("error");
    match err {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let code = json_str(v, "code")
                .or_else(|| json_str(v, "name"))
                .unwrap_or_default();
            Some((code, s.trim().to_string()))
        }
        Some(Value::Object(_)) => {
            let e = err?;
            let code = json_str(e, "code")
                .or_else(|| json_str(e, "type"))
                .or_else(|| json_str(e, "name"))
                .unwrap_or_default();
            let msg = json_str(e, "message")
                .or_else(|| json_str(e, "details"))
                .or_else(|| json_str(v, "message"))
                .unwrap_or_else(|| code.clone());
            (!msg.trim().is_empty()).then_some((code, msg.trim().to_string()))
        }
        _ => {
            let code = json_str(v, "code")
                .or_else(|| json_str(v, "name"))
                .unwrap_or_default();
            let msg = json_str(v, "message")
                .or_else(|| json_str(v, "details"))
                .or_else(|| json_str(v, "result"))
                .unwrap_or_default();
            (!msg.trim().is_empty() || !code.is_empty()).then_some((code, msg.trim().to_string()))
        }
    }
}

/// `true` si una línea de stderr de Junie representa un error real (ignora el banner del log).
fn is_junie_stderr_error(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("Junie ") && trimmed.contains("): log file:") {
        return false;
    }
    if looks_like_error(trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("junie failed")
        || lower.starts_with("cannot parse input json")
        || lower.starts_with("no task found in the input json")
        || lower.starts_with("the task text is empty")
}

fn project_arg(worktree: &Path) -> OsString {
    let mut arg = OsString::from("--project=");
    arg.push(worktree.as_os_str());
    arg
}

impl JunieClient {
    fn binary(&self) -> Result<PathBuf, AdapterError> {
        self.binary
            .clone()
            .or_else(|| find_junie(self.data_dir.as_deref()))
            .ok_or_else(|| AdapterError::NotInstalled("junie".into()))
    }

    /// Clasifica un error sin perder fallos no reconocidos (caen a `ProviderError`).
    fn error_event(&self, code: &str, text: &str) -> Vec<AgentEvent> {
        let full = if code.is_empty() || text.contains(code) {
            text.to_string()
        } else if text.is_empty() {
            code.to_string()
        } else {
            format!("{code}: {text}")
        };
        let err = self.parse_error(&full).unwrap_or_else(|| ProviderError {
            failure_type: FailureType::ProviderError,
            raw_code: (!code.is_empty()).then(|| code.to_string()),
            message: symphony_core::redact(&full).chars().take(500).collect(),
            retry_after_ms: parse_retry_after_ms(&full),
            resets_at: None,
            transient: false,
        });
        vec![AgentEvent::ProviderError(err)]
    }

    fn base_spec(&self, req: &SpawnRequest) -> Result<ProcessSpec, AdapterError> {
        let mut spec = ProcessSpec::new(self.binary()?)
            .args([
                "--skip-update-check",
                "--disable-plan-mode",
                "--input-format=json",
                "--output-format=json-stream",
            ])
            .arg(project_arg(&req.worktree))
            .cwd(&req.worktree)
            .with_stdin();
        if !req.model.is_empty() && req.model != DEFAULT_MODEL {
            spec = spec.arg(format!("--model={}", req.model));
        }
        for (k, v) in &req.env {
            if !symphony_adapter_common::is_internal_env(k) {
                spec = spec.env(k, v);
            }
        }
        Ok(spec)
    }
}

impl ProviderAdapter for JunieClient {
    fn provider_id(&self) -> &'static str {
        OWN_PROVIDER
    }

    fn display_name(&self) -> &'static str {
        "Junie"
    }

    fn cli_name(&self) -> &'static str {
        "junie"
    }

    fn detect(&self) -> Result<Detection, AdapterError> {
        let cli_path = self.binary()?;
        if let Some(version) = version_from_install(&cli_path) {
            return Ok(Detection { cli_path, version });
        }
        let out = Command::new(&cli_path)
            .arg("--version")
            .stdin(Stdio::null())
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let version = parse_version_output(&text).unwrap_or_default();
        if !out.status.success() || version.is_empty() {
            return Err(AdapterError::Invalid(format!(
                "`junie --version` respondió: {}",
                text.trim()
            )));
        }
        Ok(Detection { cli_path, version })
    }

    fn auth_status(&self) -> AuthStatus {
        AuthStatus::Unknown
    }

    fn list_models(&self) -> Vec<ModelInfo> {
        let mut out = vec![ModelInfo {
            id: format!("{OWN_PROVIDER}/{DEFAULT_MODEL}"),
            cli_model_id: DEFAULT_MODEL.into(),
            display_name: "Junie (modelo configurado)".into(),
        }];
        let listed = self
            .binary()
            .ok()
            .and_then(|binary| {
                self.models_cache
                    .clone()
                    .or_else(default_models_cache)
                    .map(|cache| cached_list_models(&binary, &cache))
            })
            .unwrap_or_default();
        out.extend(listed);
        if !out.iter().any(|m| m.cli_model_id == JUNIE_LITE_MODEL) {
            out.push(ModelInfo {
                id: canonical_id(JUNIE_LITE_MODEL),
                cli_model_id: JUNIE_LITE_MODEL.into(),
                display_name: "Junie · Junie Lite".into(),
            });
        }
        out
    }

    fn supports_hooks(&self) -> bool {
        false
    }

    fn hooks_can_hold(&self) -> Option<bool> {
        None
    }

    fn spawn_spec(&self, req: &SpawnRequest) -> Result<ProcessSpec, AdapterError> {
        self.base_spec(req)
    }

    fn resume_spec(&self, req: &ResumeRequest) -> Result<ProcessSpec, AdapterError> {
        let id = req.cli_session_id.trim();
        if id.is_empty() {
            return Err(AdapterError::Invalid("cli_session_id vacío".into()));
        }
        Ok(self
            .base_spec(&req.spawn)?
            .arg(format!("--session-id={id}")))
    }

    fn attach_spec(
        &self,
        cli_session_id: &str,
        model: &str,
        worktree: &Path,
    ) -> Result<ProcessSpec, AdapterError> {
        let id = cli_session_id.trim();
        if id.is_empty() {
            return Err(AdapterError::Invalid("cli_session_id vacío".into()));
        }
        let mut spec = ProcessSpec::new(self.binary()?)
            .arg(format!("--session-id={id}"))
            .arg("--resume")
            .arg(project_arg(worktree));
        if !model.is_empty() && model != DEFAULT_MODEL {
            spec = spec.arg(format!("--model={model}"));
        }
        Ok(spec.cwd(worktree))
    }

    fn encode_prompt(&self, prompt: &str) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(&json!({ "task": prompt })).unwrap_or_default();
        bytes.push(b'\n');
        bytes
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
        match v.get("type").and_then(Value::as_str) {
            Some("session") => json_str(&v, "sessionId")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|id| {
                    vec![AgentEvent::SessionStarted {
                        cli_session_id: Some(id),
                        model: json_str(&v, "model").filter(|m| !m.trim().is_empty()),
                    }]
                })
                .unwrap_or_default(),
            Some("step") => step_events(&v),
            Some("result") => {
                let status = v.get("status").and_then(Value::as_str).unwrap_or("");
                let is_err_status = matches!(status, "error" | "failed" | "failure");
                let has_err_field = v.get("error").is_some_and(|e| !e.is_null());
                if is_err_status || has_err_field {
                    let (code, msg) = extract_error_text(&v)
                        .unwrap_or_else(|| (status.to_string(), "Junie result failed".into()));
                    return self.error_event(&code, &msg);
                }
                let mut out = Vec::new();
                let result_text = json_str(&v, "result").filter(|s| !s.trim().is_empty());
                if let Some(ref text) = result_text {
                    out.push(AgentEvent::AssistantText { text: text.clone() });
                }
                if let Some(changes) = v.get("changes").and_then(Value::as_array) {
                    for item in changes {
                        if let Some(path) = change_path(item) {
                            out.push(AgentEvent::FileModified {
                                tool: "junie".into(),
                                path: Some(path),
                            });
                        }
                    }
                }
                if let Some(context_tokens) = usage_context_tokens(&v["llmUsage"]) {
                    out.push(AgentEvent::TurnUsage { context_tokens });
                }
                out.push(AgentEvent::TurnFinished {
                    last_message: result_text,
                });
                out
            }
            Some("error") => {
                let (code, msg) = extract_error_text(&v)
                    .unwrap_or_else(|| ("error".into(), "Junie stream error".into()));
                let mut events = self.error_event(&code, &msg);
                let retry = v["retryAfterMs"]
                    .as_u64()
                    .or_else(|| v["error"]["retryAfterMs"].as_u64());
                if let (Some(AgentEvent::ProviderError(pe)), Some(ms)) = (events.first_mut(), retry)
                {
                    pe.retry_after_ms = pe.retry_after_ms.or(Some(ms));
                }
                events
            }
            _ => Vec::new(),
        }
    }

    fn parse_stderr_line(&self, line: &str) -> Vec<AgentEvent> {
        if !is_junie_stderr_error(line) {
            return Vec::new();
        }
        if let Some(err) = self.parse_error(line) {
            return vec![AgentEvent::ProviderError(err)];
        }
        if line.trim().to_ascii_lowercase().starts_with("junie failed") {
            return self.error_event("", line.trim());
        }
        Vec::new()
    }

    fn parse_hook(&self, _payload: &Value) -> Vec<AgentEvent> {
        Vec::new()
    }

    fn parse_error(&self, text: &str) -> Option<ProviderError> {
        let lower = text.to_lowercase();
        let (failure_type, code, transient) = if lower.contains("invalid model")
            || lower.contains("model_not_found")
            || lower.contains("model not found")
        {
            (FailureType::ModelUnavailable, "model_not_found", false)
        } else if lower.contains("billing_error")
            || lower.contains("insufficient credits")
            || lower.contains("out of credits")
            || lower.contains("credit balance")
        {
            (FailureType::AccountLimit, "billing_error", false)
        } else if lower.contains("quota exceeded")
            || lower.contains("usage limit")
            || lower.contains("daily quota")
        {
            (FailureType::DailyQuota, "quota", false)
        } else if lower.contains("rate_limit")
            || lower.contains("rate limit")
            || has_token(&lower, "429")
            || lower.contains("too many requests")
        {
            (FailureType::TempRateLimit, "rate_limit", true)
        } else if lower.contains("quota") {
            (FailureType::DailyQuota, "quota", false)
        } else if lower.contains("authentication_failed")
            || lower.contains("unauthorized")
            || has_token(&lower, "401")
            || lower.contains("invalid api key")
            || lower.contains("invalid token")
            || lower.contains("not authenticated")
            || lower.contains("login required")
        {
            (FailureType::Auth, "authentication_failed", false)
        } else if lower.contains("max_output_tokens")
            || lower.contains("context length exceeded")
            || lower.contains("context_length_exceeded")
        {
            (FailureType::ModelLimit, "max_output_tokens", false)
        } else if lower.contains("cannot parse input json")
            || lower.contains("no task found in the input json")
            || lower.contains("the task text is empty")
        {
            (FailureType::ProviderError, "invalid_input", false)
        } else if lower.contains("server_error")
            || lower.contains("internal server error")
            || has_token(&lower, "500")
            || has_token(&lower, "502")
            || has_token(&lower, "503")
            || lower.contains("overloaded")
        {
            (FailureType::ProviderError, "server_error", false)
        } else if lower.contains("model_refused") || lower.contains("country_forbidden") {
            (FailureType::ProviderError, "provider_error", false)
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

impl ProviderAdapter for JunieAdapter {
    fn provider_id(&self) -> &'static str {
        JunieClient::default().provider_id()
    }
    fn display_name(&self) -> &'static str {
        JunieClient::default().display_name()
    }
    fn cli_name(&self) -> &'static str {
        JunieClient::default().cli_name()
    }
    fn detect(&self) -> Result<Detection, AdapterError> {
        JunieClient::default().detect()
    }
    fn auth_status(&self) -> AuthStatus {
        JunieClient::default().auth_status()
    }
    fn list_models(&self) -> Vec<ModelInfo> {
        JunieClient::default().list_models()
    }
    fn supports_hooks(&self) -> bool {
        JunieClient::default().supports_hooks()
    }
    fn hooks_can_hold(&self) -> Option<bool> {
        JunieClient::default().hooks_can_hold()
    }
    fn spawn_spec(&self, req: &SpawnRequest) -> Result<ProcessSpec, AdapterError> {
        JunieClient::default().spawn_spec(req)
    }
    fn resume_spec(&self, req: &ResumeRequest) -> Result<ProcessSpec, AdapterError> {
        JunieClient::default().resume_spec(req)
    }
    fn attach_spec(
        &self,
        cli_session_id: &str,
        model: &str,
        worktree: &Path,
    ) -> Result<ProcessSpec, AdapterError> {
        JunieClient::default().attach_spec(cli_session_id, model, worktree)
    }
    fn encode_prompt(&self, prompt: &str) -> Vec<u8> {
        JunieClient::default().encode_prompt(prompt)
    }
    fn close_stdin_after_prompt(&self) -> bool {
        JunieClient::default().close_stdin_after_prompt()
    }
    fn encode_user_message(&self, text: &str) -> Option<Vec<u8>> {
        JunieClient::default().encode_user_message(text)
    }
    fn parse_stream_line(&self, line: &str) -> Vec<AgentEvent> {
        JunieClient::default().parse_stream_line(line)
    }
    fn parse_stderr_line(&self, line: &str) -> Vec<AgentEvent> {
        JunieClient::default().parse_stderr_line(line)
    }
    fn parse_hook(&self, payload: &Value) -> Vec<AgentEvent> {
        JunieClient::default().parse_hook(payload)
    }
    fn parse_error(&self, text: &str) -> Option<ProviderError> {
        JunieClient::default().parse_error(text)
    }
}

/// Directorio de fixtures reales grabados para Junie (`fixtures/junie/`).
pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/junie")
}
