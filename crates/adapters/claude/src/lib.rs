//! Adapter de Claude Code (`docs/research/cli-claude-code.md`, ADR-0003, ADR-0005).
//!
//! - Lanza `claude -p --input-format stream-json --output-format stream-json --verbose`
//!   (headless; los mensajes a media tarea entran por stdin).
//! - Hooks por invocación con `--settings '<json>'`: nada se escribe en el worktree.
//! - **Nunca `--bare`**: no usa el login de la suscripción.
//! - Fuentes: los hooks mandan en herramientas y turnos; el stream aporta la sesión,
//!   el texto, los reintentos de API y la cuota. Así nada se cuenta dos veces.
//! - Adjuntos (ADR-0026 §1): Claude Code no tiene flag CLI para archivos locales (`--file` es solo
//!   para Anthropic Files API). Se usa el formato `@ruta` (con comillas si hay espacios) en
//!   `frame_attachments`, que funciona tanto en `spawn`/`resume` como en mensajes a media tarea
//!   sobre `--input-format stream-json` sin incrustar base64 en el stream.
//! - Symphony no lee credenciales: el login es cosa del CLI.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use symphony_adapter_common::hooks::{classify_error_category, parse_standard_hook};
use symphony_adapter_common::{
    AdapterError, AgentEvent, AuthStatus, Detection, HookCommand, ModelInfo, ProcessSpec,
    ProviderAdapter, ProviderError, QuotaSnapshot, ResumeRequest, SpawnRequest, has_token,
    parse_retry_after_ms,
};
use symphony_core::{Attachment, FailureType};

/// Eventos de hook que Symphony escucha.
const HOOK_EVENTS: [&str; 8] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "Stop",
    "StopFailure",
    "SessionEnd",
];
/// `timeout` explícito del hook (ADR-0003): mayor que la espera máxima de `symphony hook emit`.
const HOOK_TIMEOUT_SECS: u64 = symphony_adapter_common::hooks::HoldTimes::CLAUDE.hook_secs;

#[derive(Debug, Clone)]
pub struct ClaudeAdapter {
    /// Ejecutable a usar; `None` = detectarlo.
    pub binary: Option<PathBuf>,
    /// `--permission-mode` para headless (sin diálogos). Lo decide la config del usuario.
    pub permission_mode: String,
}

impl Default for ClaudeAdapter {
    fn default() -> Self {
        Self {
            binary: None,
            permission_mode: "acceptEdits".into(),
        }
    }
}

/// Busca `claude`: el binario nativo del paquete npm (evita el shim `.cmd`,
/// LEARNINGS Test A/B) o lo que haya en el PATH.
fn find_claude() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if cfg!(windows) && dir.join("claude.cmd").is_file() {
            let native = dir
                .join("node_modules")
                .join("@anthropic-ai")
                .join("claude-code")
                .join("bin")
                .join("claude.exe");
            if native.is_file() {
                return Some(native);
            }
        }
        let exe = dir.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
        if exe.is_file() {
            return Some(exe);
        }
    }
    None
}

/// Comando del hook con comillas de shell tipo bash (Claude corre los hooks así, P01 Test B).
///
/// Comillas simples: bash no expande nada adentro (`$`, comillas invertidas), así una
/// ruta rara no puede inyectar comandos. Una `'` se escribe `'\''`.
fn hook_command_line(hook: &HookCommand) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\\', "/").replace('\'', "'\\''"));
    std::iter::once(quote(&hook.program.to_string_lossy()))
        .chain(hook.args.iter().map(|a| quote(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// JSON para `--settings`: cada evento llama al hook de Symphony.
pub fn hook_settings(hook: &HookCommand) -> Value {
    let handler = json!([{ "hooks": [{ "type": "command", "command": hook_command_line(hook), "timeout": HOOK_TIMEOUT_SECS }] }]);
    let hooks: serde_json::Map<String, Value> = HOOK_EVENTS
        .iter()
        .map(|e| ((*e).to_string(), handler.clone()))
        .collect();
    json!({ "hooks": hooks })
}

fn format_at_ref(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.chars().any(char::is_whitespace) {
        format!("@\"{raw}\"")
    } else {
        format!("@{raw}")
    }
}

fn user_message(text: &str) -> Vec<u8> {
    let mut line =
        json!({ "type": "user", "message": { "role": "user", "content": text } }).to_string();
    line.push('\n');
    line.into_bytes()
}

fn s(v: &Value, key: &str) -> Option<String> {
    symphony_adapter_common::json_str(v, key)
}

impl ClaudeAdapter {
    fn binary(&self) -> Result<PathBuf, AdapterError> {
        self.binary
            .clone()
            .or_else(find_claude)
            .ok_or_else(|| AdapterError::NotInstalled("claude".into()))
    }

    fn base_spec(&self, req: &SpawnRequest) -> Result<ProcessSpec, AdapterError> {
        let mut spec = ProcessSpec::new(self.binary()?)
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                // Deltas de texto para ver la respuesta mientras se escribe (P11.5.S3).
                "--include-partial-messages",
            ])
            .args(["--model", &req.model])
            .args(["--permission-mode", &self.permission_mode])
            .cwd(&req.worktree)
            .with_stdin();
        if let Some(hook) = &req.hook {
            spec = spec.arg("--settings").arg(hook_settings(hook).to_string());
        }
        // Broker MCP del contexto (P09.S8). Sin verificar en vivo: necesita cuota (STATUS).
        // Más los servidores de `mcp.toml` (P09.S9): se permiten por servidor, porque en
        // headless nadie puede contestar el permiso.
        let mut servers = serde_json::Map::new();
        let mut allowed: Vec<String> = Vec::new();
        if let Some((cmd, env)) = symphony_adapter_common::broker(req) {
            let name = symphony_adapter_common::MCP_SERVER_NAME;
            servers.insert(
                name.into(),
                json!({
                    "command": cmd.program.to_string_lossy(),
                    "args": cmd.args,
                    "env": env.into_iter().collect::<std::collections::BTreeMap<_, _>>(),
                }),
            );
            allowed.extend(
                symphony_adapter_common::MCP_TOOLS
                    .iter()
                    .map(|t| format!("mcp__{name}__{t}")),
            );
            // Harness de Symphony (ADR-0019): sin herramientas propias de Claude Code, solo
            // las del broker. `--tools ""` apaga todas las nativas; los MCP siguen.
            if symphony_adapter_common::harness_on(req) {
                allowed.extend(
                    symphony_adapter_common::HARNESS_TOOLS
                        .iter()
                        .map(|t| format!("mcp__{name}__{t}")),
                );
                spec = spec
                    .args(["--tools", ""])
                    .arg("--append-system-prompt")
                    .arg(symphony_adapter_common::harness_prompt(req));
            }
        }
        for m in symphony_adapter_common::extra_mcp(req) {
            let def = if m.http {
                json!({ "type": "http", "url": m.url })
            } else {
                json!({
                    "command": m.command,
                    "args": m.args,
                    "env": m.env.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
                })
            };
            allowed.push(format!("mcp__{}", m.name));
            servers.insert(m.name, def);
        }
        if !servers.is_empty() {
            spec = spec
                .arg("--mcp-config")
                .arg(json!({ "mcpServers": servers }).to_string())
                .arg("--allowedTools")
                .arg(allowed.join(","));
        }
        if req
            .env
            .iter()
            .any(|(k, _)| k == symphony_adapter_common::ENV_LEAN)
        {
            spec = spec.arg("--strict-mcp-config");
        }
        // Skills compartidas como plugin de sesión: sin tocar el repo ni `~/.claude`.
        if let Some(dir) = symphony_adapter_common::plugin_dir(req) {
            spec = spec.arg("--plugin-dir").arg(dir);
        }
        for (k, v) in &req.env {
            if !symphony_adapter_common::is_internal_env(k) {
                spec = spec.env(k, v);
            }
        }
        Ok(spec)
    }
}

impl ProviderAdapter for ClaudeAdapter {
    fn provider_id(&self) -> &'static str {
        "anthropic"
    }

    fn display_name(&self) -> &'static str {
        "Claude"
    }

    fn cli_name(&self) -> &'static str {
        "claude"
    }

    fn detect(&self) -> Result<Detection, AdapterError> {
        let cli_path = self.binary()?;
        let out = Command::new(&cli_path)
            .arg("--version")
            .stdin(Stdio::null())
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        // "2.1.281 (Claude Code)"
        let version = text.split_whitespace().next().unwrap_or("").to_string();
        if !out.status.success() || version.is_empty() {
            return Err(AdapterError::Invalid(format!(
                "`claude --version` respondió: {}",
                text.trim()
            )));
        }
        Ok(Detection { cli_path, version })
    }

    /// Sin leer credenciales no hay forma confiable de saberlo antes de correr:
    /// el primer `StopFailure(authentication_failed)` lo dice.
    fn auth_status(&self) -> AuthStatus {
        AuthStatus::Unknown
    }

    fn list_models(&self) -> Vec<ModelInfo> {
        // Alias estables de Claude Code (model-config); el modelo real sale de `system/init`.
        [
            ("opus", "Opus"),
            ("sonnet", "Sonnet"),
            ("haiku", "Haiku"),
            ("fable", "Fable"),
        ]
        .iter()
        .map(|(alias, name)| ModelInfo {
            id: format!("claude/{alias}"),
            cli_model_id: (*alias).into(),
            display_name: format!("Claude {name}"),
        })
        .collect()
    }

    fn supports_hooks(&self) -> bool {
        true
    }

    fn hooks_can_hold(&self) -> Option<bool> {
        Some(true)
    }

    fn spawn_spec(&self, req: &SpawnRequest) -> Result<ProcessSpec, AdapterError> {
        let spec = self.base_spec(req)?;
        Ok(match &req.session_id {
            Some(id) => spec.args(["--session-id", id]),
            None => spec,
        })
    }

    fn resume_spec(&self, req: &ResumeRequest) -> Result<ProcessSpec, AdapterError> {
        Ok(self
            .base_spec(&req.spawn)?
            .args(["--resume", &req.cli_session_id]))
    }

    /// Claude Code recibe los adjuntos como menciones `@ruta` en el prompt (ADR-0026 §1),
    /// compatible con `spawn`, `resume` y mensajes a media tarea sobre `stream-json`.
    fn frame_attachments(&self, prompt: &str, attachments: &[Attachment]) -> String {
        if attachments.is_empty() {
            return prompt.to_string();
        }
        let mut out = format!("{prompt}\n\nArchivos adjuntos:");
        for a in attachments {
            out.push_str(&format!("\n- {} ({})", format_at_ref(&a.path), a.mime));
        }
        out
    }

    fn encode_prompt(&self, prompt: &str) -> Vec<u8> {
        user_message(prompt)
    }

    fn attach_spec(
        &self,
        cli_session_id: &str,
        model: &str,
        worktree: &Path,
    ) -> Result<ProcessSpec, AdapterError> {
        Ok(ProcessSpec::new(self.binary()?)
            .args(["--resume", cli_session_id, "--model", model])
            .args(["--permission-mode", &self.permission_mode])
            .cwd(worktree))
    }

    fn close_stdin_after_prompt(&self) -> bool {
        false
    }

    fn encode_user_message(&self, text: &str) -> Option<Vec<u8>> {
        Some(user_message(text))
    }

    /// Claude Code es el único CLI con `/compact` real (ADR-0013 D2, enmienda 2026-10-30).
    fn slash_compact(&self) -> Option<&'static str> {
        Some("/compact")
    }

    fn parse_stream_line(&self, line: &str) -> Vec<AgentEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match (
            v.get("type").and_then(Value::as_str),
            v.get("subtype").and_then(Value::as_str),
        ) {
            (Some("system"), Some("init")) => {
                vec![AgentEvent::SessionStarted {
                    cli_session_id: s(&v, "session_id"),
                    model: s(&v, "model"),
                }]
            }
            (Some("system"), Some("api_retry")) => {
                let category = s(&v, "error").unwrap_or_else(|| "unknown".into());
                vec![AgentEvent::ProviderError(ProviderError {
                    failure_type: classify_error_category(&category)
                        .unwrap_or(FailureType::Unknown),
                    raw_code: v
                        .get("error_status")
                        .filter(|c| !c.is_null())
                        .map(|c| c.to_string())
                        .or(Some(category)),
                    message: String::new(),
                    retry_after_ms: v.get("retry_delay_ms").and_then(Value::as_u64),
                    resets_at: None,
                    transient: true,
                })]
            }
            (Some("assistant"), _) => v["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| c["type"] == "text")
                .filter_map(|c| c["text"].as_str())
                .filter(|t| !t.trim().is_empty())
                .map(|t| AgentEvent::AssistantText {
                    text: t.to_string(),
                })
                .collect(),
            // Texto parcial (`--include-partial-messages`); el resto de `stream_event`
            // (inicio de bloque, JSON de herramientas, razonamiento) no interesa.
            (Some("stream_event"), _) => {
                let e = &v["event"];
                match (e["type"].as_str(), e["delta"]["type"].as_str()) {
                    (Some("content_block_delta"), Some("text_delta")) => e["delta"]["text"]
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .map(|t| {
                            vec![AgentEvent::AssistantDelta {
                                text: t.to_string(),
                            }]
                        })
                        .unwrap_or_default(),
                    _ => Vec::new(),
                }
            }
            // Eco de un mensaje del usuario (`--replay-user-messages`); los tool_result van por hooks.
            (Some("user"), _) if v.get("isReplay").and_then(Value::as_bool) == Some(true) => {
                match &v["message"]["content"] {
                    Value::String(t) => vec![AgentEvent::UserMessage { text: t.clone() }],
                    _ => Vec::new(),
                }
            }
            (Some("rate_limit_event"), _) => v["rate_limit_info"]["unifiedWindows"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(window, w)| {
                    Some(AgentEvent::Quota(QuotaSnapshot {
                        window: window.clone(),
                        used_fraction: w.get("utilization")?.as_f64()?,
                        resets_at: w.get("resetsAt").and_then(Value::as_i64),
                    }))
                })
                .collect(),
            (Some("result"), _) if v.get("is_error").and_then(Value::as_bool) == Some(true) => {
                let text = s(&v, "result").unwrap_or_default();
                if let Some(e) = self.parse_error(&text) {
                    vec![AgentEvent::ProviderError(e)]
                } else {
                    let subtype = s(&v, "subtype");
                    let error = ProviderError {
                        failure_type: FailureType::Unknown,
                        raw_code: subtype,
                        message: symphony_core::redact(&text).chars().take(500).collect(),
                        retry_after_ms: parse_retry_after_ms(&text),
                        resets_at: None,
                        transient: false,
                    };
                    vec![
                        AgentEvent::ProviderError(error),
                        AgentEvent::TurnFinished {
                            last_message: s(&v, "result"),
                        },
                    ]
                }
            }
            // Fin del turno: con `--input-format stream-json` el CLI no sale solo;
            // el runtime cierra stdin al ver este evento (ADR-0005, adenda P07).
            (Some("result"), _) => {
                // ponytail: `usage` suma todas las llamadas del turno; sobreestima el contexto
                // real. Suficiente para un umbral grueso; afinar si el gate de S9 lo pide.
                let u = &v["usage"];
                let tokens: u64 = [
                    "input_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .filter_map(|k| u[*k].as_u64())
                .sum();
                let mut events = Vec::new();
                if tokens > 0 {
                    events.push(AgentEvent::TurnUsage {
                        context_tokens: tokens,
                    });
                }
                events.push(AgentEvent::TurnFinished {
                    last_message: s(&v, "result"),
                });
                events
            }
            _ => Vec::new(),
        }
    }

    fn parse_hook(&self, payload: &Value) -> Vec<AgentEvent> {
        parse_standard_hook(payload)
    }

    fn parse_error(&self, text: &str) -> Option<ProviderError> {
        let lower = text.to_lowercase();
        // Un modelo que la suscripción no incluye (p. ej. Fable sin créditos) llega como 429
        // `rate_limit_error`, pero esperar no lo arregla: es el modelo el que no se puede usar
        // (dogfooding 2026-10-24: el failover eligió `claude/fable` y quedó esperando).
        let (failure_type, code) =
            if lower.contains("credits_required") || lower.contains("usage credits are required") {
                (FailureType::ModelUnavailable, "credits_required")
            } else if lower.contains("usage limit")
                || lower.contains("limit will reset")
                || lower.contains("weekly limit")
            {
                (
                    if lower.contains("weekly") {
                        FailureType::WeeklyQuota
                    } else {
                        FailureType::DailyQuota
                    },
                    "usage_limit",
                )
            } else if lower.contains("rate_limit")
                || lower.contains("rate limit")
                || has_token(&lower, "429")
            {
                (FailureType::TempRateLimit, "rate_limit")
            } else if lower.contains("authentication")
                || lower.contains("/login")
                || lower.contains("not logged in")
                || has_token(&lower, "401")
            {
                (FailureType::Auth, "authentication_failed")
            } else if lower.contains("overloaded")
                || has_token(&lower, "529")
                || lower.contains("server_error")
            {
                (FailureType::ProviderError, "overloaded")
            } else if lower.contains("model_not_found") || lower.contains("model not found") {
                (FailureType::ModelUnavailable, "model_not_found")
            } else if lower.contains("connection error")
                || lower.contains("network")
                || lower.contains("enotfound")
                || lower.contains("econnreset")
            {
                (FailureType::Network, "network")
            } else {
                return None;
            };
        Some(ProviderError {
            failure_type,
            raw_code: Some(code.into()),
            message: symphony_core::redact(text).chars().take(500).collect(),
            retry_after_ms: parse_retry_after_ms(text),
            resets_at: None,
            transient: failure_type == FailureType::TempRateLimit,
        })
    }
}

/// Fixtures L1 reales, sanitizados (`fixtures/providers/claude-code/`).
pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/providers/claude-code")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_with_unrecognized_error_emits_provider_error_and_turn_finished() {
        let adapter = ClaudeAdapter::default();
        let line = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"Reached maximum number of turns"}"#;
        let events = adapter.parse_stream_line(line);
        assert_eq!(events.len(), 2);
        match &events[0] {
            AgentEvent::ProviderError(e) => {
                assert_eq!(e.failure_type, FailureType::Unknown);
                assert_eq!(e.raw_code.as_deref(), Some("error_max_turns"));
                assert_eq!(e.message, "Reached maximum number of turns");
                assert!(!e.transient);
            }
            other => panic!("esperaba ProviderError, obtuve {other:?}"),
        }
        match &events[1] {
            AgentEvent::TurnFinished { last_message } => {
                assert_eq!(
                    last_message.as_deref(),
                    Some("Reached maximum number of turns")
                );
            }
            other => panic!("esperaba TurnFinished, obtuve {other:?}"),
        }
    }

    #[test]
    fn numbers_containing_status_codes_are_not_false_positive_errors() {
        let adapter = ClaudeAdapter::default();
        assert!(
            adapter
                .parse_error("Corregí 4010 líneas, el build falló")
                .is_none()
        );
        assert!(adapter.parse_error("Procesadas 4290 peticiones").is_none());
        assert!(adapter.parse_error("Línea 5290 con warning").is_none());
    }
}
