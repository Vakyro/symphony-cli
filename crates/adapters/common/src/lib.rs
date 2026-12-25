//! Contrato de los provider adapters (STACK §18.1, §20; IDEA §5.2–§5.3).
//!
//! Un adapter traduce un CLI oficial a términos de Symphony: cómo lanzarlo,
//! cómo inyectarle hooks sin tocar el repo, y cómo leer su stream, sus hooks y
//! sus errores como [`AgentEvent`] canónicos. **El core nunca hace
//! `if provider == "claude"`**: todo lo específico vive detrás de este trait.
//!
//! Forma concreta del trait de STACK §18.1: `spawn`/`resume` devuelven un
//! [`ProcessSpec`] que lanza el supervisor genérico (`symphony-process`);
//! `stop` es genérico (`terminate_tree`); la salud sale de los errores parseados.
//! Todos los métodos son síncronos y puros, así el trait se usa como `dyn`.

pub mod contract;
pub mod hooks;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use symphony_core::{Attachment, FailureType};
pub use symphony_process::ProcessSpec;

/// El primer `<dir>/<name><EXE_SUFFIX>` del `PATH` que sea un archivo.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        .find(|p| p.is_file())
}

/// El campo de texto `key` de un objeto JSON.
pub fn json_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// `true` si `token` aparece en `text` como palabra entera: `429` sí, `4290` y `a401b` no.
pub fn has_token(text: &str, token: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|w| w == token)
}

/// Tope de un `retry_after`: más allá de una semana el texto no es una espera fiable.
const RETRY_AFTER_MAX_MS: u64 = 7 * 24 * 3600 * 1000;

/// La espera que un mensaje de error pide («Retry-After: 30», «try again in 5 minutes»,
/// «retry after 1h 30m»), en milisegundos. Solo duraciones relativas: una hora de reloj
/// («try again at 5 PM») o una fecha («retry after 2026-10-03T05:00:00Z») no se interpretan.
/// Un número sin unidad vale segundos solo detrás de `Retry-After`, que es su semántica HTTP.
pub fn parse_retry_after_ms(text: &str) -> Option<u64> {
    let lower = text.to_lowercase();
    const KEYS: [(&str, bool); 6] = [
        ("retry-after", true),
        ("retry after", false),
        ("retry in", false),
        ("try again in", false),
        ("try again after", false),
        ("resets in", false),
    ];
    KEYS.iter().find_map(|(key, bare_ok)| {
        let at = lower.find(key)?;
        parse_duration_prefix(&lower[at + key.len()..], *bare_ok)
    })
}

/// «30s», «5 minutes», «1h 30m», «2 minutes and 30 seconds». Solo el primer término puede ir
/// sin unidad (y solo con `bare_ok`); un número seguido de `-`, `:` o `t` es parte de una fecha.
fn parse_duration_prefix(s: &str, bare_ok: bool) -> Option<u64> {
    let mut rest = s.trim_start_matches([' ', ':', '=', '~']);
    let mut total_ms = 0.0_f64;
    let mut terms = 0;
    loop {
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let Ok(n) = rest[..digits].parse::<f64>() else {
            break;
        };
        let after_number = &rest[digits..];
        if after_number.starts_with(['-', ':', '/']) {
            return None; // fecha u hora de reloj
        }
        let after_number = after_number.trim_start();
        let unit_len = after_number
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after_number.len());
        let (unit, after) = after_number.split_at(unit_len);
        let factor = match unit {
            "ms" | "msec" | "millisecond" | "milliseconds" => 1.0,
            "s" | "sec" | "secs" | "second" | "seconds" => 1000.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000.0,
            "d" | "day" | "days" => 86_400_000.0,
            "" if terms == 0 && bare_ok => 1000.0,
            _ => break,
        };
        total_ms += n * factor;
        terms += 1;
        rest = after.trim_start_matches([' ', ',']);
        if let Some(r) = rest.strip_prefix("and ") {
            rest = r.trim_start();
        }
    }
    (terms > 0 && total_ms.is_finite() && total_ms >= 0.0)
        .then(|| (total_ms.round() as u64).min(RETRY_AFTER_MAX_MS))
}

/// Una línea de texto plano (stderr o stdout) que parece un error (`Error: …`, `fatal: …`).
/// El resto es ruido y no debe clasificarse: un «429» en una ruta no es un límite de uso.
pub fn looks_like_error(line: &str) -> bool {
    let l = line.trim_start().to_lowercase();
    l.starts_with("error") || l.starts_with("fatal")
}

/// Evento canónico (IDEA §5.3). Venga del stream o de un hook, se ve igual.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Arrancó o se reanudó la sesión del CLI (`AgentStarted`).
    SessionStarted {
        cli_session_id: Option<String>,
        model: Option<String>,
    },
    TurnStarted,
    /// Terminó el turno. `last_message`: fuente del "qué seguía" del checkpoint (H1).
    TurnFinished {
        last_message: Option<String>,
    },
    AssistantText {
        text: String,
    },
    /// Trozo de texto del asistente mientras se escribe (P11.5.S3). Efímero: el bus lo difunde
    /// pero no lo persiste; el mensaje completo llega después como `AssistantText`.
    AssistantDelta {
        text: String,
    },
    UserMessage {
        text: String,
    },
    ToolRequested {
        tool_use_id: Option<String>,
        tool: String,
        kind: ToolKind,
        command: Option<String>,
    },
    ToolFinished {
        tool_use_id: Option<String>,
        tool: String,
        kind: ToolKind,
        ok: bool,
        exit_code: Option<i32>,
    },
    ToolOutput {
        tool_use_id: Option<String>,
        tool: String,
        text: String,
    },
    FileModified {
        tool: String,
        path: Option<String>,
    },
    ProviderError(ProviderError),
    /// Cuota conocida que reportó el CLI (Claude: `rate_limit_event`; Codex: rollout).
    Quota(QuotaSnapshot),
    AgentStopped {
        reason: Option<String>,
    },
    /// Uso de contexto que reportó el CLI al terminar un turno (tokens de entrada, con caché).
    TurnUsage {
        context_tokens: u64,
    },
    /// El agente cambió de estado (la difunde el daemon; ningún CLI la emite).
    StateChanged {
        from: String,
        to: String,
        reason: Option<String>,
    },
}

impl AgentEvent {
    /// Valor para `events.type` (DB §3.F), con los nombres de IDEA §5.3.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::SessionStarted { .. } => "AgentStarted",
            Self::TurnStarted => "TurnStarted",
            Self::TurnFinished { .. } => "TurnFinished",
            Self::AssistantText { .. } => "AssistantText",
            Self::AssistantDelta { .. } => "AssistantDelta",
            Self::UserMessage { .. } => "UserMessage",
            Self::ToolRequested {
                kind: ToolKind::Command,
                ..
            } => "CommandRequested",
            Self::ToolRequested { .. } => "ToolRequested",
            Self::ToolFinished {
                kind: ToolKind::Command,
                ..
            } => "CommandFinished",
            Self::ToolFinished { .. } => "ToolFinished",
            Self::ToolOutput { .. } => "ToolOutput",
            Self::FileModified { .. } => "FileModified",
            Self::ProviderError(_) => "ProviderError",
            Self::Quota(_) => "QuotaUpdated",
            Self::AgentStopped { .. } => "AgentStopped",
            Self::TurnUsage { .. } => "TurnUsage",
            Self::StateChanged { .. } => "AgentStateChanged",
        }
    }
}

/// Qué clase de herramienta es, para el scheduler y los checkpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Shell (`Bash`, `exec_command`): candidato a retención del scheduler.
    Command,
    /// Escribe archivos (`Write`, `Edit`, `apply_patch`).
    Edit,
    Other,
}

/// Error ya clasificado (DB `provider_failures`). Un 429 no es una cuota agotada.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderError {
    pub failure_type: FailureType,
    /// Código crudo: `429`, `rate_limit`, exit code, texto clave.
    pub raw_code: Option<String>,
    /// Mensaje ya redactado (sin secretos).
    pub message: String,
    pub retry_after_ms: Option<u64>,
    /// Epoch en segundos, si el CLI lo informa.
    pub resets_at: Option<i64>,
    /// `true` si el CLI mismo va a reintentar (el run sigue vivo).
    pub transient: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    /// `five_hour`, `seven_day`, …
    pub window: String,
    /// 0–1.
    pub used_fraction: f64,
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub cli_path: PathBuf,
    pub version: String,
}

/// Estado de login según lo que reporta el CLI. Symphony nunca lee credenciales.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStatus {
    Ok,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    /// Canónico: `claude/sonnet`.
    pub id: String,
    /// Lo que espera el CLI en `--model`.
    pub cli_model_id: String,
    pub display_name: String,
}

/// Comando que el CLI tiene que ejecutar como hook (`symphony hook emit …`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// Nombre con que cada CLI conoce al broker MCP del contexto (P09.S8).
pub const MCP_SERVER_NAME: &str = "symphony-context";
/// Herramientas del broker: los CLIs que piden permiso por herramienta las permiten por nombre.
pub const MCP_TOOLS: [&str; 3] = ["context_search", "context_retrieve", "context_lines"];

/// Herramientas del harness de Symphony (ADR-0019) que el broker suma cuando el agente corre en él.
pub const HARNESS_TOOLS: [&str; 6] = ["read", "write", "edit", "glob", "grep", "shell"];
/// Variable que marca que el agente corre en el harness de Symphony. Llega al broker por el
/// filtro `SYMPHONY_*` de [`broker`].
pub const ENV_HARNESS: &str = "SYMPHONY_HARNESS";

/// ¿Este spawn corre en el harness de Symphony?
pub fn harness_on(req: &SpawnRequest) -> bool {
    req.env
        .iter()
        .any(|(k, v)| k == ENV_HARNESS && !v.is_empty())
}

/// Lo que se le dice al modelo cuando corre en el harness (se suma a su prompt de sistema).
pub const HARNESS_PROMPT: &str = "You are working inside Symphony. Your tools are the MCP tools \
read, write, edit, glob, grep and shell (server symphony-context); other built-in tools are not available. \
Paths are relative to your working directory. Read a file before editing it, and use shell for git, builds, \
tests and anything else. In chat replies, use [[symphony:title]], [[symphony:bullet]], [[symphony:highlight]], [[symphony:warning]], [[symphony:error]] or [[symphony:table]] spans when a visual distinction helps; leave ordinary text unmarked.";
pub const ENV_HARNESS_STYLE: &str = "SYMPHONY_HARNESS_STYLE";
pub const FLINTSTONE_PROMPT: &str = " Reply in Flintstone style: be compressed and direct, with no filler. Keep only the answer and necessary details.";

/// Carpeta (dentro del home del proyecto) y nombres de los envoltorios que ponen en la cola de
/// comandos pesados a los CLIs sin harness ni hooks.
pub const SHIMS_DIR: &str = "shims";
pub const SHIMS: [&str; 12] = [
    "cargo", "npm", "pnpm", "yarn", "bun", "npx", "pytest", "go", "dotnet", "gradle", "mvn", "make",
];

pub fn harness_prompt(req: &SpawnRequest) -> String {
    let mut prompt = HARNESS_PROMPT.to_owned();
    if req
        .env
        .iter()
        .find(|(key, _)| key == ENV_HARNESS_STYLE)
        .is_none_or(|(_, value)| value != "normal")
    {
        prompt.push_str(FLINTSTONE_PROMPT);
    }
    prompt
}

/// El broker (`symphony mcp serve`) en el mismo ejecutable que el hook, con las variables del
/// agente que tiene que ver (`SYMPHONY_*`: ningún CLI se las pasa solo a un servidor MCP) y el
/// `build-dir` de Cargo compartido (o el `CARGO_TARGET_DIR` del usuario), que usan los `shell`
/// del harness.
/// `None` si el spawn no lleva hook o si `SYMPHONY_NO_MCP` está definida (apagado de emergencia).
pub fn broker(req: &SpawnRequest) -> Option<(HookCommand, Vec<(String, String)>)> {
    if std::env::var_os("SYMPHONY_NO_MCP").is_some() {
        return None;
    }
    let hook = req.hook.as_ref()?;
    let command = HookCommand {
        program: hook.program.clone(),
        args: vec!["mcp".into(), "serve".into()],
    };
    let env = req
        .env
        .iter()
        .filter(|(k, _)| {
            (k.starts_with("SYMPHONY_") && !is_internal_env(k))
                || k == "CARGO_TARGET_DIR"
                || k == "CARGO_BUILD_BUILD_DIR"
                || k == "CARGO_BUILD_JOBS"
                || k == "NEXTEST_TEST_THREADS"
                || k == "VITEST_MAX_WORKERS"
        })
        .cloned()
        .collect();
    Some((command, env))
}

/// Cuánto vale una lista de modelos guardada antes de pedirla de nuevo.
const MODELS_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
/// Tras este tiempo una consulta lanzada ya terminó (`<cli> models` tarda unos segundos).
const MODELS_SETTLE: std::time::Duration = std::time::Duration::from_secs(30);
/// Una consulta que sigue sin terminar tras esto se da por colgada.
const MODELS_STALE: std::time::Duration = std::time::Duration::from_secs(600);

/// La salida guardada de `<binary> models`. Si falta o venció, pide una nueva **sin esperarla**:
/// lanza el CLI suelto, con la salida a `<cache>.tmp`, y la próxima llamada la promueve si
/// `valid`. Así el proceso que la pidió puede morir sin perderla, y hay un lanzamiento a la vez
/// (el `.tmp` se crea con `create_new`).
pub fn cached_models_output(
    binary: &std::path::Path,
    path: &std::path::Path,
    valid: impl Fn(&str) -> bool,
) -> Option<String> {
    use std::process::{Command, Stdio};
    let tmp = path.with_extension("tmp");
    let age = |p: &std::path::Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
    };
    if age(&tmp).is_some_and(|a| a > MODELS_SETTLE) {
        if std::fs::read_to_string(&tmp).is_ok_and(|t| valid(&t)) {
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
                .arg("models")
                .stdin(Stdio::null())
                .stdout(Stdio::from(out))
                .stderr(Stdio::null())
                .spawn();
            if started.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
    std::fs::read_to_string(path).ok()
}

/// Variable con los servidores MCP extra del usuario (`mcp.toml`), en JSON (P09.S9).
pub const ENV_MCP_EXTRA: &str = "SYMPHONY_MCP_EXTRA";
/// Variable con el plugin de sesión que lleva las skills compartidas (P09.S9).
pub const ENV_PLUGIN_DIR: &str = "SYMPHONY_PLUGIN_DIR";
/// Agente en segundo plano (no el chat): el CLI arranca solo con los servidores MCP de Symphony
/// y de `mcp.toml`, no con todos los del usuario, que cuestan cientos de MB por agente.
pub const ENV_LEAN: &str = "SYMPHONY_LEAN";

/// `true` si la variable de entorno es de transporte interno entre el daemon y los
/// adapters y nunca debe propagarse al entorno del proceso CLI ni de sus herramientas.
pub fn is_internal_env(key: &str) -> bool {
    key == ENV_MCP_EXTRA || key == ENV_PLUGIN_DIR || key == ENV_LEAN
}

/// Un servidor MCP del usuario que se registra por invocación.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraMcp {
    pub name: String,
    pub http: bool,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub url: Option<String>,
}

/// Los servidores de `mcp.toml` habilitados que el daemon dejó en `SYMPHONY_MCP_EXTRA`.
/// Vacío si no hay, si el JSON no se entiende o si `SYMPHONY_NO_MCP` está definida.
pub fn extra_mcp(req: &SpawnRequest) -> Vec<ExtraMcp> {
    if std::env::var_os("SYMPHONY_NO_MCP").is_some() {
        return Vec::new();
    }
    let Some(raw) = req.env.iter().find(|(k, _)| k == ENV_MCP_EXTRA) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw.1) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| {
            let name = json_str(v, "name").filter(|n| !n.is_empty() && n != MCP_SERVER_NAME)?;
            let http = v["transport"] == "http";
            let env = v["env"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            Some(ExtraMcp {
                name,
                http,
                command: json_str(v, "command"),
                args: v["args"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                env,
                url: json_str(v, "url"),
            })
        })
        .collect()
}

/// El plugin de sesión con las skills compartidas, si el daemon preparó uno.
pub fn plugin_dir(req: &SpawnRequest) -> Option<PathBuf> {
    req.env
        .iter()
        .find(|(k, _)| k == ENV_PLUGIN_DIR)
        .map(|(_, v)| PathBuf::from(v))
        .filter(|p| !p.as_os_str().is_empty())
}

/// `prompt` seguido de la lista de adjuntos, para CLIs sin soporte nativo (ADR-0026).
pub fn attachments_as_text(prompt: &str, attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return prompt.to_string();
    }
    let mut out = format!(
        "{prompt}

Archivos adjuntos (léelos con tus herramientas):"
    );
    for a in attachments {
        out.push_str(&format!(
            "
- {} ({})",
            a.path.display(),
            a.mime
        ));
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnRequest {
    pub worktree: PathBuf,
    /// `cli_model_id` del modelo elegido.
    pub model: String,
    /// Prompt inicial (objetivo o handoff). Va por stdin, nunca como argumento (LEARNINGS Test B).
    pub prompt: String,
    /// ID que Symphony fija para la sesión del CLI, si el CLI lo permite.
    pub session_id: Option<String>,
    pub hook: Option<HookCommand>,
    /// Variables que heredan el CLI y sus hooks (p. ej. `SYMPHONY_AGENT_ID`).
    pub env: Vec<(String, String)>,
    /// Imágenes y archivos del prompt (ADR-0026). Un adapter con soporte nativo los pasa en
    /// `spawn_spec` (p. ej. `codex -i`); si no, [`ProviderAdapter::frame_attachments`] los cita.
    pub attachments: Vec<Attachment>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResumeRequest {
    pub spawn: SpawnRequest,
    /// Sesión del CLI a continuar (`agent_runs.cli_session_id`).
    pub cli_session_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("no se encontró el CLI `{0}`")]
    NotInstalled(String),
    #[error("{0}")]
    Invalid(String),
    #[error("E/S: {0}")]
    Io(#[from] std::io::Error),
}

pub trait ProviderAdapter: Send + Sync {
    /// Slug estable del proveedor (`providers.id`): `anthropic`, `openai`, …
    fn provider_id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    /// Nombre del ejecutable (`providers.cli_name`): `claude`, `codex`, …
    fn cli_name(&self) -> &'static str;

    fn detect(&self) -> Result<Detection, AdapterError>;
    fn auth_status(&self) -> AuthStatus;
    fn list_models(&self) -> Vec<ModelInfo>;
    fn supports_hooks(&self) -> bool;
    /// Resultado de Test C (ADR-0003) para `providers.hooks_can_hold`; `None` = no probado.
    fn hooks_can_hold(&self) -> Option<bool>;

    /// Comando para lanzar un turno nuevo en el worktree, con hooks inyectados por invocación.
    fn spawn_spec(&self, req: &SpawnRequest) -> Result<ProcessSpec, AdapterError>;
    /// Comando para continuar una sesión existente (`resume`).
    fn resume_spec(&self, req: &ResumeRequest) -> Result<ProcessSpec, AdapterError>;
    /// La sesión del agente en el CLI oficial, **interactivo**, para que Leo la
    /// abra en su propia terminal (attach, ADR-0005). `model` es el del CLI.
    fn attach_spec(
        &self,
        cli_session_id: &str,
        model: &str,
        worktree: &std::path::Path,
    ) -> Result<ProcessSpec, AdapterError>;
    /// El prompt tal como se le entrega al CLI. Por omisión, el mismo; un CLI que no sabe que su
    /// directorio de trabajo es un worktree aislado (OpenCode toma como raíz el repo principal)
    /// lo enmarca aquí. Lo que se registra como mensaje del usuario sigue siendo el original.
    fn frame_prompt(&self, prompt: &str, _worktree: &std::path::Path) -> String {
        prompt.to_string()
    }
    /// El prompt con los adjuntos que el CLI **no** recibe de forma nativa (ADR-0026). Por
    /// omisión los cita por ruta para que el agente los lea con sus herramientas. Un adapter
    /// que los pasa como flags en `spawn_spec` devuelve aquí solo los que no soporta.
    fn frame_attachments(&self, prompt: &str, attachments: &[Attachment]) -> String {
        attachments_as_text(prompt, attachments)
    }
    /// Bytes a escribir en stdin para el prompt inicial.
    fn encode_prompt(&self, prompt: &str) -> Vec<u8>;
    /// `true` si el CLI lee el prompt hasta EOF (Codex `exec -`): el runtime cierra stdin
    /// después de escribirlo. `false` si stdin queda abierto para más mensajes (Claude).
    fn close_stdin_after_prompt(&self) -> bool;
    /// Bytes para un mensaje del usuario a media tarea, o `None` si el CLI solo los
    /// acepta entre turnos (Codex, ADR-0005).
    fn encode_user_message(&self, text: &str) -> Option<Vec<u8>>;

    /// Comando de compactación de contexto que el CLI acepta como mensaje sobre su sesión
    /// viva (ADR-0013 D2, enmienda 2026-10-30). Solo Claude Code tiene `/compact` real; el
    /// resto de proveedores compacta con un handoff a sesión nueva (assembler de contexto).
    fn slash_compact(&self) -> Option<&'static str> {
        None
    }

    /// Una línea de stdout del CLI → eventos. Nunca falla: lo que no entiende lo ignora.
    fn parse_stream_line(&self, line: &str) -> Vec<AgentEvent>;
    /// Una línea de stderr del CLI → eventos (ADR-0009). Por defecto, ninguno: solo la
    /// implementan los CLIs que dan por stderr algo que Symphony necesita (id de sesión, errores).
    fn parse_stderr_line(&self, _line: &str) -> Vec<AgentEvent> {
        Vec::new()
    }
    /// El payload JSON de un hook → eventos.
    fn parse_hook(&self, payload: &Value) -> Vec<AgentEvent>;
    /// Texto de error (stderr, mensaje de fallo) → error clasificado, si lo reconoce.
    fn parse_error(&self, text: &str) -> Option<ProviderError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_env_identifies_transport_variables() {
        assert!(is_internal_env(ENV_MCP_EXTRA));
        assert!(is_internal_env(ENV_PLUGIN_DIR));
        assert!(!is_internal_env("SYMPHONY_AGENT_ID"));
        assert!(!is_internal_env("CARGO_TARGET_DIR"));
    }

    #[test]
    fn harness_prompt_teaches_chat_markers() {
        for marker in ["title", "bullet", "highlight", "warning", "error", "table"] {
            assert!(HARNESS_PROMPT.contains(&format!("[[symphony:{marker}]]")));
        }
        assert!(HARNESS_PROMPT.contains("leave ordinary text unmarked"));
    }

    #[test]
    fn harness_prompt_uses_flintstone_by_default_and_can_disable_it() {
        let req = SpawnRequest {
            worktree: PathBuf::new(),
            model: String::new(),
            prompt: String::new(),
            session_id: None,
            attachments: Vec::new(),
            hook: None,
            env: vec![],
        };
        assert!(harness_prompt(&req).contains("Flintstone"));
        let req = SpawnRequest {
            worktree: PathBuf::new(),
            model: String::new(),
            prompt: String::new(),
            session_id: None,
            attachments: Vec::new(),
            hook: None,
            env: vec![(ENV_HARNESS_STYLE.into(), "normal".into())],
        };
        assert!(!harness_prompt(&req).contains("Flintstone"));
    }

    #[test]
    fn attachments_as_text_lists_paths_or_keeps_prompt() {
        assert_eq!(attachments_as_text("hola", &[]), "hola");
        let t = attachments_as_text("mira", &[Attachment::from_path("/a/b.png")]);
        assert!(t.starts_with(
            "mira

"
        ));
        assert!(t.contains("b.png (image/png)"));
    }
}
