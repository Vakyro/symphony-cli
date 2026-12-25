//! Estado de la TUI y su lógica (FLOW §4–§8, §12, §13, §16), sin E/S:
//! `update` recibe un `Msg` y devuelve las llamadas IPC que hay que hacer.
//! Así cada vista se prueba con `TestBackend`, sin daemon ni terminal.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

use crate::branches::{DeleteAction, PendingDelete, delete_key};
use crate::mascot;
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// 00 Chat: la vista inicial (P07.5.S7).
    Chat,
    /// 01 Launch.
    Launch,
    /// 01 Launch, rama "no parece un repo".
    NotARepo,
    /// 02 First-run Setup.
    FirstRun,
    /// 03 Provider Setup.
    ProviderSetup,
    /// 05 New Agent.
    NewAgent,
    /// 13 Model Picker.
    ModelPicker,
    /// 06–09 y 12: vista de agente con pestañas.
    Agent,
    /// 14 Explain Route: por qué se eligió el modelo del agente.
    ExplainRoute,
    /// 22 Providers.
    Providers,
    /// 30 Recovery Center.
    Recovery,
    /// 20 Context Overview: qué entró al último handoff del agente.
    ContextOverview,
    /// 21 Context Object: el original de un `ctx://`.
    ContextObject,
    /// 32 Shared Skills.
    SharedSkills,
    /// 33 Shared MCP / Tools.
    SharedMcp,
    /// 35 Usage / Context Stats.
    Stats,
    /// 15 Task List.
    Tasks,
    /// 16 Task Detail.
    TaskDetail,
    /// 17 Milestone Review.
    Milestones,
    /// 36 Avance del plan: % del plan, fases y agentes con su rama y tarea (P17.S6).
    Plan,
    /// 37 Ramas de git: estado, cambiar sin confirmar y borrar con confirmación (P17.S6).
    Branches,
    /// 38 Status global: uso del mes por modelo/proveedor entre proyectos y heatmap (P17.S6).
    GlobalStatus,
    /// 18 System / Resources.
    System,
    /// 19 Performance Profile.
    PerformanceProfile,
    /// 28 Validation.
    Validation,
    /// 26 Merge Preflight.
    MergePreflight,
    /// 27 Conflict Review.
    ConflictReview,
    /// 29 Review Agent Result.
    ReviewResult,
    /// Ayuda: atajos y versión (S3b).
    /// Vista previa de un archivo (`/ver`).
    Preview,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Conversation,
    Activity,
    Changes,
    History,
    Processes,
}

impl Tab {
    pub const ALL: [Tab; 6] = [
        Tab::Overview,
        Tab::Conversation,
        Tab::Activity,
        Tab::Changes,
        Tab::History,
        Tab::Processes,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Overview => "Resumen",
            Tab::Conversation => "Conversación",
            Tab::Activity => "Actividad",
            Tab::Changes => "Cambios",
            Tab::History => "Historial",
            Tab::Processes => "Procesos",
        }
    }

    fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
}

/// Una opción del desplegable del chat (`/`, `$`, `@`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// Lo que reemplaza a la palabra que se escribe.
    pub insert: String,
    pub label: String,
    pub desc: String,
    /// Comando de Symphony (Enter lo corre) y no texto para el modelo.
    pub command: bool,
}

/// Comandos de Symphony que se escriben en el chat con `/`. Lo demás que empiece con `/` va al
/// modelo (las skills de Claude).
pub const CHAT_COMMANDS: [(&str, &str); 22] = [
    (
        "modelo",
        "elige el modelo del próximo mensaje (también Tab)",
    ),
    ("spawn", "lanza un agente: /spawn [modelo] <tarea>"),
    ("ver", "vista previa de un archivo: /ver <archivo>"),
    (
        "adjuntar",
        "manda un archivo con el próximo mensaje (o arrástralo)",
    ),
    ("orchester", "planea una tarea y la reparte entre agentes"),
    ("agente", "abre un agente: /agente <nombre>"),
    ("nuevo", "formulario de agente nuevo"),
    ("proveedores", "estado, cuotas y login de los proveedores"),
    ("recovery", "problemas por recuperar"),
    ("tareas", "lista de tareas"),
    ("milestones", "milestones del proyecto"),
    ("avance", "avance del plan y agentes por rama"),
    ("ramas", "ramas de git"),
    ("global", "uso del mes entre proyectos"),
    ("sistema", "CPU, RAM y cola de operaciones"),
    ("perfil", "perfil de rendimiento (ECO, BALANCED…)"),
    ("contexto", "qué entró al último handoff"),
    ("skills", "skills compartidas"),
    ("mcp", "servidores MCP compartidos"),
    ("stats", "uso de tokens y contexto"),
    ("ayuda", "atajos de teclado"),
    ("salir", "cierra Symphony"),
];

/// Nombres de antes (en inglés) que siguen funcionando con `/`, sin salir en el desplegable.
const COMMAND_ALIASES: [&str; 19] = [
    "model",
    "help",
    "agent",
    "new",
    "providers",
    "context",
    "ctx",
    "tasks",
    "task",
    "milestone",
    "plan",
    "branches",
    "status",
    "system",
    "sys",
    "profile",
    "performance",
    "usage",
    "quit",
];

/// Comandos que necesitan algo después: Enter en el desplegable solo los completa.
const COMMANDS_WITH_ARGS: [&str; 6] = ["spawn", "orchester", "agente", "modelo", "ver", "adjuntar"];

/// A qué responde una llamada IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Req {
    ProjectStatus,
    ProjectInit,
    Providers,
    ProviderToggle,
    Agents,
    Models,
    Recovery,
    RecoveryAct,
    Create,
    Inspect,
    Logs,
    Activity,
    Diff,
    History,
    Processes,
    Control,
    Send,
    Interrupt,
    Switch,
    Attach,
    Export,
    SkillsAnthropic,
    SkillsOpenai,
    ChatGet,
    ChatCreate,
    Profiles,
    Explain,
    ContextInspect,
    ContextRaw,
    SharedSkills,
    SharedMcp,
    SharedToggle,
    ContextStats,
    Usage,
    Tasks,
    TaskDeps,
    Milestones,
    MilestoneDecide,
    System,
    PerformanceSet,
    ValidationGet,
    ValidationRun,
    MergeGet,
    MergePrepare,
    MergeAction,
    ReviewStart,
    /// chat → `main` (P11.5.S6): preflight, pedir la revisión e integrar.
    ChatMerge,
    ChatMergeReview,
    ChatMergeIntegrate,
    /// `config.ui` (P17.S4): si la TUI puede animar (mascota del chat).
    UiConfig,
    MilestoneCreate,
    /// Resolver la sugerencia de modelo pendiente (cambiar, mantener, no sugerir).
    SuggestionResolve,
    /// 37: `git.branches`, `git.checkout` y `git.delete_branch` (P17.S6).
    /// `/orchester` (P19.S5): planeador, estado del plan y lanzamiento del lote aprobado.
    OrchesterPlan,
    OrchesterStatus,
    OrchesterLaunch,
    GitBranches,
    GitCheckout,
    GitDelete,
    /// 38: `usage.global` entre proyectos (ADR-0022, P17.S6).
    UsageGlobal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub req: Req,
    pub method: &'static str,
    pub params: Value,
}

/// Error que devolvió el daemon (o la conexión).
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectPhase {
    Start,
    Move,
    End,
}

/// Texto seleccionado con el ratón: de `start` a `end` (columna, fila), en orden de lectura.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub start: (u16, u16),
    pub end: (u16, u16),
    /// Ya se soltó el botón: el loop copia el texto una vez.
    pub done: bool,
    pub copied: bool,
}

impl Selection {
    /// Extremos ordenados por posición de lectura (fila y luego columna).
    pub fn ordered(&self) -> ((u16, u16), (u16, u16)) {
        let key = |p: (u16, u16)| (p.1, p.0);
        if key(self.start) <= key(self.end) {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Key(KeyEvent),
    Reply(Req, Result<Value, Failure>),
    /// Evento del bus (`agent.event`, `bus.lagged`).
    Event(String, Value),
    /// Reloj (ms desde epoch): refresco y edades relativas.
    Tick(i64),
    Preview(Box<crate::preview::Preview>),
    Resize,
    /// Texto pegado en la terminal (pegado entre corchetes: los saltos de línea no son Enter).
    Paste(String),
    /// Rueda del ratón: positivo = hacia atrás en el historial.
    Scroll(i16),
    /// Arrastre del ratón para seleccionar texto (columna, fila de la pantalla).
    Select(SelectPhase, u16, u16),
    Disconnected(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    Info(String),
    Error(String),
}

/// `ctx://file/<ruta>` con los escapes de `symphony_context::uri` (la TUI no depende de ese
/// crate; un test de integración compara las dos).
pub fn ctx_file_uri(path: &str) -> String {
    let esc = path
        .replace('%', "%25")
        .replace('@', "%40")
        .replace('?', "%3F")
        .replace('#', "%23");
    format!("ctx://file/{esc}")
}

/// Lee avisos locales del repo (`.symphony/anuncios.md`), sin red. Devuelve hasta 8 líneas no vacías.
fn load_local_news(cwd: &str) -> Vec<String> {
    let path = std::path::Path::new(cwd)
        .join(".symphony")
        .join("anuncios.md");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(8)
        .map(str::to_string)
        .collect()
}

/// Versión del binario (del crate), para el recuadro de ayuda.
pub const SYMPHONY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Líneas sumadas y quitadas de un archivo en el diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub path: String,
    pub added: usize,
    pub removed: usize,
}

/// Líneas `+N −M` por archivo de un diff unificado (`git diff`), en el orden en que salen.
///
/// `+++`/`---` son cabecera solo mientras no haya empezado el hunk (`@@`); dentro del hunk son
/// contenido como cualquier otra línea: quitar un comentario `-- x` de un `.sql` se ve `--- x`
/// en el diff y también cuenta.
pub fn diff_stats(diff: &str) -> Vec<FileStat> {
    let lines: Vec<&str> = diff.lines().collect();
    let mut stats: Vec<FileStat> = Vec::new();
    let mut current: Option<(String, usize, usize)> = None;
    let mut plus_minus: Option<String> = None;
    let mut in_hunk = false;

    for line in &lines {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            record(&mut stats, current.take());
            plus_minus = None;
            in_hunk = false;
            current = git_diff_path(rest).map(|p| (p, 0, 0));
            continue;
        }

        if let Some(body) = line
            .strip_prefix("Binary files ")
            .and_then(|b| b.strip_suffix(" differ"))
        {
            if current.is_none() {
                current = binary_path(body).map(|p| (p, 0, 0));
            }
            continue;
        }

        if line.starts_with("@@") {
            in_hunk = true;
            continue;
        }

        if let Some(rest) = line.strip_prefix("--- ")
            && !in_hunk
        {
            // Cabecera del lado `a/`; solo sirve si el `+++` es `/dev/null` (borrado).
            if current.is_none() {
                plus_minus = side_path(rest, "a/");
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("+++ ")
            && !in_hunk
        {
            if current.is_none() {
                current = side_path(rest, "b/")
                    .or_else(|| plus_minus.take())
                    .map(|p| (p, 0, 0));
            }
            continue;
        }

        if line.starts_with('\\') {
            continue;
        }

        if let Some((_, added, removed)) = current.as_mut() {
            if line.starts_with('+') {
                *added += 1;
            } else if line.starts_with('-') {
                *removed += 1;
            }
        }
    }

    record(&mut stats, current.take());
    stats
}

/// Suma un archivo al resumen; si el path ya salió (dos bloques del mismo archivo), acumula.
fn record(stats: &mut Vec<FileStat>, file: Option<(String, usize, usize)>) {
    let Some((path, added, removed)) = file else {
        return;
    };
    match stats.iter_mut().find(|f| f.path == path) {
        Some(f) => {
            f.added += added;
            f.removed += removed;
        }
        None => stats.push(FileStat {
            path,
            added,
            removed,
        }),
    }
}

/// Ruta del lado `b/` de `diff --git a/x b/y`. Git entrecomilla y escapa las rutas raras, y en
/// ese caso la forma es `"a/x" "b/y"`.
fn git_diff_path(rest: &str) -> Option<String> {
    let raw = match rest.rfind("\" \"") {
        Some(i) => rest[i + 2..].trim(),
        None => &rest[rest.rfind(" b/")? + 1..],
    };
    side_path(raw, "b/")
}

/// Ruta del lado `b/` de un `Binary files a/x and b/y differ` (0/0 en el resumen).
fn binary_path(body: &str) -> Option<String> {
    let i = body.rfind(" and ")?;
    side_path(body[i + 5..].trim(), "b/")
}

/// Ruta de una cabecera `--- a/x` / `+++ b/x`: quita el prefijo del lado y las comillas de git.
/// `/dev/null` no es un archivo, así que devuelve `None` y el nombre sale del otro lado.
fn side_path(raw: &str, prefix: &str) -> Option<String> {
    let raw = raw.split('\t').next().unwrap_or(raw).trim();
    let path = unquote(raw);
    let path = path.strip_prefix(prefix).unwrap_or(&path);
    (!path.is_empty() && path != "/dev/null").then(|| path.to_string())
}

/// Deshace el entrecomillado C de git: `"b/caf\303\251"` → `b/café`.
fn unquote(path: &str) -> String {
    let Some(inner) = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else {
        return path.to_string();
    };
    let bytes = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        let Some(&c) = bytes.get(i) else { break };
        match c {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'0'..=b'7' => {
                // Octal de hasta tres cifras (`\303\251` = é en UTF-8).
                let mut v = 0u32;
                let mut n = 0;
                while n < 3
                    && let Some(&d @ b'0'..=b'7') = bytes.get(i)
                {
                    v = v * 8 + u32::from(d - b'0');
                    i += 1;
                    n += 1;
                }
                out.push(v as u8);
                continue;
            }
            _ => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Cuánto dura un aviso del pie (ms).
const NOTICE_TTL_MS: i64 = 8_000;

pub const PERFORMANCE: [(&str, &str); 4] = [
    ("ECO", "Eco"),
    ("BALANCED", "Balanced"),
    ("PERFORMANCE", "Performance"),
    ("CUSTOM", "Custom"),
];
pub const FAILOVER: [(&str, &str); 3] = [
    ("ANY", "Cualquier proveedor"),
    ("SAME_PROVIDER", "Solo el mismo"),
    ("NONE", "Desactivado"),
];
pub const PRIORITY: [(i64, &str); 3] = [(0, "Normal"), (1, "Alta"), (-1, "Baja")];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FirstRun {
    pub name: String,
    pub performance: usize,
    pub failover: usize,
    /// 0 nombre · 1 rendimiento · 2 failover · 3 continuar.
    pub field: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NewAgent {
    pub task: String,
    pub exec: Exec,
    pub model: Option<String>,
    /// Profile elegido (`@code`…) cuando `exec == Exec::Profile`.
    pub profile: Option<String>,
    pub failover: usize,
    pub priority: usize,
    /// 0 tarea · 1 ejecución · 2 failover · 3 prioridad · 4 crear.
    pub field: usize,
}

/// Cómo se elige el executor de un agente nuevo (FLOW §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Exec {
    /// Un modelo exacto: se obedece y no se sustituye en silencio.
    Exact,
    /// Un profile: Symphony elige entre los modelos utilizables ahora.
    Profile,
    /// Se decide después.
    #[default]
    Later,
}

impl Exec {
    fn cycle(self, forward: bool) -> Self {
        const ALL: [Exec; 3] = [Exec::Exact, Exec::Profile, Exec::Later];
        let i = ALL.iter().position(|e| *e == self).unwrap_or(0);
        ALL[cycle(i, ALL.len(), forward)]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickFor {
    NewAgent,
    Switch,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentView {
    pub id: String,
    pub tab: Tab,
    pub inspect: Value,
    pub messages: Vec<Value>,
    /// Texto del mensaje en curso, mientras el agente lo escribe (vacío si no hay).
    pub partial: String,
    pub activity: Vec<Value>,
    pub diff: String,
    pub history: Value,
    pub processes: Value,
    pub process_output: String,
    pub scroll: u16,
    /// Tope de `scroll` en Conversación (lo fija el render): ahí `scroll` cuenta desde el final.
    pub scroll_max: std::cell::Cell<u16>,
    /// Escribiendo un mensaje para el executor.
    pub typing: bool,
    pub input: String,
    /// Se pulsó `x` una vez: la segunda confirma el stop.
    pub confirm_stop: bool,
}

/// Desplaza la vista de agente; positivo = hacia lo más nuevo / hacia abajo. En Conversación
/// `scroll` cuenta desde el final (con tope); en el resto, desde el principio.
fn scroll_view(a: &mut AgentView, toward_newer: i32) {
    let now = i32::from(a.scroll);
    let to = if a.tab == Tab::Conversation {
        (now - toward_newer).clamp(0, i32::from(a.scroll_max.get()))
    } else {
        (now + toward_newer).max(0)
    };
    a.scroll = u16::try_from(to).unwrap_or(u16::MAX);
}

impl AgentView {
    fn new(id: String) -> Self {
        Self {
            id,
            tab: Tab::Overview,
            inspect: Value::Null,
            messages: Vec::new(),
            partial: String::new(),
            activity: Vec::new(),
            diff: String::new(),
            history: Value::Null,
            processes: Value::Null,
            process_output: String::new(),
            scroll: 0,
            scroll_max: std::cell::Cell::new(u16::MAX),
            typing: false,
            input: String::new(),
            confirm_stop: false,
        }
    }

    /// Tiene un turno en curso (o esperando su lugar en la cola de comandos pesados).
    pub fn busy(&self) -> bool {
        matches!(self.state(), "RUNNING" | "WAITING_RESOURCE" | "TESTING")
    }

    pub fn state(&self) -> &str {
        self.inspect["agent"]["state"].as_str().unwrap_or("")
    }

    /// La sugerencia de modelo pendiente (FLOW §8.5), si hay.
    pub fn suggestion(&self) -> Option<&Value> {
        let s = &self.inspect["suggestion"];
        (!s.is_null()).then_some(s)
    }

    /// La decisión de compactación pendiente (P18.S3): la sesión llegó al tope de tareas
    /// (`[plan] compact_every_tasks`) y Symphony espera que el usuario elija entre
    /// compactar (`agent.next_phase`) y permitir una sesión larga (`agent.long_session`).
    pub fn awaits_compact(&self) -> bool {
        self.inspect["agent"]["awaits_compact"]
            .as_bool()
            .unwrap_or(false)
    }

    /// La llamada que resuelve la sugerencia pendiente con `action` (`switch`, `keep`, `mute`).
    fn resolve_suggestion(&self, action: &str) -> Option<Call> {
        let id = self.suggestion()?["id"].as_str()?;
        Some(call(
            Req::SuggestionResolve,
            "suggestion.resolve",
            json!({ "id": id, "action": action }),
        ))
    }

    /// Modelo del run abierto o, si no hay, del último que tuvo.
    pub fn model(&self) -> Option<&str> {
        self.inspect["current_run"]["model_id"]
            .as_str()
            .or_else(|| self.inspect["runs"].as_array()?.last()?["model_id"].as_str())
    }
}

/// Cada cuántos ticks (1 s) se relee la vista aunque no llegue ningún evento.
/// Los cambios de estado de agentes llegan por el bus (`AgentStateChanged`, P07.5.S5):
/// esto es solo la red de seguridad para lo que no emite eventos.
pub const POLL_TICKS: u64 = 15;

#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub screen: Screen,
    /// Pantalla desde la que se abrió la ayuda, para volver con Esc.
    pub help_from: Option<Screen>,
    /// Carpeta desde la que se abrió Symphony.
    pub cwd: String,
    /// Avisos del repo local (`.symphony/anuncios.md`), leídos una sola vez al arrancar.
    pub news: Vec<String>,
    /// Respuesta de `project.status` (`Null` hasta que llega).
    pub project: Value,
    pub providers: Vec<Value>,
    pub agents: Vec<Value>,
    pub models: Vec<Value>,
    /// Profiles de routing (`profiles.list`).
    pub profiles: Vec<Value>,
    /// Decisiones de routing del agente abierto (`route.explain`).
    pub explain: Option<Value>,
    /// Catálogo de skills y comandos por proveedor (`anthropic`, `openai`) para el autocompletado.
    pub skills: std::collections::HashMap<String, Vec<Value>>,
    /// Opción elegida en el desplegable de skills.
    pub skill_sel: usize,
    /// Lo escrito cuando se cerró el desplegable con Esc: mientras no cambie, no se reabre.
    pub skill_dismissed: Option<String>,
    /// Archivos del proyecto (`git ls-files`) para completar `@`.
    pub files: Vec<String>,
    /// Agente resaltado en la barra lateral del chat.
    pub side_sel: usize,
    pub recovery: Vec<Value>,
    /// 20: `context.inspect` del agente abierto (o del chat).
    pub ctx_overview: Option<Value>,
    /// Archivo que el loop debe leer para la vista previa (lo toma con `take`) y el ya leído.
    pub preview_request: Option<std::path::PathBuf>,
    pub preview: Option<Box<crate::preview::Preview>>,
    pub preview_scroll: u16,
    /// Archivos que van con el próximo mensaje.
    pub attachments: Vec<String>,
    /// 21: `context.raw` de `ctx_uri`.
    pub ctx_object: Option<Value>,
    pub ctx_uri: Option<String>,
    /// Líneas que se bajaron en el objeto de contexto.
    pub ctx_scroll: u16,
    /// 32 y 33: lo que devuelven `skills.shared` y `mcp.list`.
    pub shared_skills: Vec<Value>,
    pub shared_mcp: Vec<Value>,
    pub shared_warnings: Vec<String>,
    /// 35: `context.stats` y `usage.get`.
    pub ctx_stats: Option<Value>,
    pub usage: Option<Value>,
    /// 15: `task.list`.
    pub tasks: Vec<Value>,
    /// 16: la tarea abierta y sus dependencias (`task.deps`).
    pub detail_task: Option<Value>,
    pub task_deps: Option<Value>,
    /// 17: `milestone.list`.
    pub milestones: Vec<Value>,
    /// 36 (P17.S6): la confirmación de borrado de rama en curso, si hay.
    pub branch_pending: Option<PendingDelete>,
    /// 37 (P17.S6): `git.branches`.
    pub branches: Vec<Value>,
    /// 38 (P17.S6): `usage.global` (status global entre proyectos, ADR-0022).
    pub global: Option<Value>,
    /// 18 y Home: `system.get`.
    pub system: Option<Value>,
    /// 19: perfil resaltado (índice en `PERFORMANCE`).
    pub perf_sel: usize,
    /// 26–29: el agente cuya validación o integración se mira.
    pub flow_agent: Option<String>,
    /// 28: `validation.get`.
    pub validation: Option<Value>,
    /// 26, 27 y 29: `merge.get`.
    pub merge: Option<Value>,
    pub selected: usize,
    pub first_run: FirstRun,
    pub new_agent: NewAgent,
    pub pick_for: PickFor,
    /// A dónde sigue Provider Setup al continuar.
    pub after_setup: Screen,
    pub agent: Option<AgentView>,
    /// El chat del proyecto (`None` hasta que exista: nace con el primer mensaje).
    pub chat: Option<AgentView>,
    pub chat_input: String,
    /// Caracteres entre el cursor y el final de `chat_input` (0 = al final).
    pub chat_back: usize,
    /// Mensaje propio que se está releyendo con ↑ (0 = el último) y el borrador que tapó.
    recall: Option<(usize, String)>,
    /// Lo que se estaba escribiendo al abrir el buscador de modelos con Tab.
    draft: Option<String>,
    /// Un `Ctrl+C` en el chat avisa; el segundo seguido sale.
    quit_armed: bool,
    /// Modelo para el próximo mensaje del chat (Tab lo cambia).
    pub chat_model: Option<String>,
    /// Líneas por encima del final que se está mirando (0 = lo más nuevo).
    pub chat_scroll: u16,
    /// Fotograma de las animaciones (lo avanza el loop mientras algo trabaja).
    pub frame: u32,
    /// Selección con el ratón en curso o ya copiada (se borra al teclear, desplazar o hacer clic).
    pub selection: Option<Selection>,
    /// Texto que el loop debe copiar al portapapeles (lo toma con `take`).
    pub copy: Option<String>,
    /// Captura del ratón (rueda). Apagada, la terminal deja seleccionar y copiar con el ratón.
    pub mouse: bool,
    /// Tope de `chat_scroll` con el tamaño actual (lo fija el render; `ui::chat`).
    pub chat_max: std::cell::Cell<u16>,
    pub notice: Option<Notice>,
    /// Cuándo se puso `notice` (ms), para que caduque solo.
    notice_at: i64,
    /// Nuevo milestone en la vista 17: `(nombre, con aprobación)` mientras se escribe.
    pub milestone_input: Option<(String, bool)>,
    /// El último preflight chat → `main` quedó listo y con revisión aprobada: la siguiente
    /// `Ctrl+G` integra. Cualquier otra tecla lo desarma.
    pub chat_merge_armed: bool,
    /// `/orchester` en curso en el chat: planeando o con el plan listo para aprobar.
    pub orchester: Option<crate::orchester::Flow>,
    pub now_ms: i64,
    pub connected: bool,
    pub quit: bool,
    /// Tema de la TUI (paleta de marca).
    pub theme: Theme,
    /// La config y el entorno permiten animar la mascota del chat (P17.S4). La parte de
    /// config se confirma con `config.ui` al arrancar; el entorno se lee una vez aquí.
    pub ui_animations: bool,
    dirty: bool,
    inflight: usize,
    ticks: u64,
}

fn call(req: Req, method: &'static str, params: Value) -> Call {
    Call {
        req,
        method,
        params,
    }
}

fn cycle(i: usize, len: usize, forward: bool) -> usize {
    if forward {
        (i + 1) % len
    } else {
        (i + len - 1) % len
    }
}

impl App {
    pub fn new(cwd: impl Into<String>) -> Self {
        let cwd = cwd.into();
        let news = load_local_news(&cwd);
        Self {
            screen: Screen::Launch,
            help_from: None,
            cwd,
            news,
            project: Value::Null,
            providers: Vec::new(),
            agents: Vec::new(),
            models: Vec::new(),
            profiles: Vec::new(),
            explain: None,
            skills: std::collections::HashMap::new(),
            skill_sel: 0,
            skill_dismissed: None,
            files: Vec::new(),
            side_sel: 0,
            recovery: Vec::new(),
            ctx_overview: None,
            ctx_object: None,
            ctx_uri: None,
            ctx_scroll: 0,
            shared_skills: Vec::new(),
            shared_mcp: Vec::new(),
            shared_warnings: Vec::new(),
            ctx_stats: None,
            usage: None,
            tasks: Vec::new(),
            detail_task: None,
            task_deps: None,
            milestones: Vec::new(),
            branch_pending: None,
            branches: Vec::new(),
            global: None,
            system: None,
            perf_sel: 1,
            flow_agent: None,
            validation: None,
            merge: None,
            selected: 0,
            first_run: FirstRun {
                performance: 1,
                ..FirstRun::default()
            },
            new_agent: NewAgent::default(),
            pick_for: PickFor::NewAgent,
            after_setup: Screen::Chat,
            agent: None,
            chat: None,
            chat_input: String::new(),
            preview_request: None,
            preview: None,
            preview_scroll: 0,
            attachments: Vec::new(),
            chat_back: 0,
            recall: None,
            draft: None,
            quit_armed: false,
            chat_model: None,
            chat_scroll: 0,
            frame: 0,
            selection: None,
            copy: None,
            notice_at: 0,
            milestone_input: None,
            chat_merge_armed: false,
            orchester: None,
            mouse: true,
            chat_max: std::cell::Cell::new(u16::MAX),
            notice: None,
            now_ms: 0,
            connected: true,
            quit: false,
            theme: Theme::from_env(),
            ui_animations: mascot::env_ok(),
            dirty: false,
            inflight: 0,
            ticks: 0,
        }
    }

    /// Las llamadas del arranque (Launch: proyecto, proveedores y config de UI).
    pub fn start(&mut self) -> Vec<Call> {
        let calls = vec![
            call(
                Req::ProjectStatus,
                "project.status",
                json!({ "project_root": self.cwd }),
            ),
            call(Req::Providers, "providers.list", json!({})),
            call(
                Req::UiConfig,
                "config.ui",
                json!({ "project_root": self.cwd }),
            ),
        ];
        self.inflight += calls.len();
        calls
    }

    pub fn update(&mut self, msg: Msg) -> Vec<Call> {
        if matches!(msg, Msg::Reply(..)) {
            self.inflight = self.inflight.saturating_sub(1);
        }
        let calls = self.handle(msg);
        self.inflight += calls.len();
        calls
    }

    /// Llegó un evento y hay lugar para releer lo que está en pantalla.
    pub fn wants_refresh(&self) -> bool {
        self.dirty && self.loaded() && self.connected && self.inflight == 0
    }

    /// Relee ya lo que está en pantalla (el loop limita la frecuencia).
    pub fn flush(&mut self) -> Vec<Call> {
        self.dirty = false;
        let calls = self.refresh();
        self.inflight += calls.len();
        calls
    }

    // --- datos derivados --------------------------------------------------

    pub fn loaded(&self) -> bool {
        !self.project.is_null()
    }

    /// Raíz del repo según el daemon (o la carpeta de arranque mientras no se sabe).
    pub fn root(&self) -> &str {
        self.project["root"].as_str().unwrap_or(&self.cwd)
    }

    pub fn project_name(&self) -> &str {
        self.project["name"].as_str().unwrap_or("")
    }

    pub fn initialized(&self) -> bool {
        self.project["initialized"].as_bool().unwrap_or(false)
    }

    /// Proveedores que necesitan atención (FLOW §4.3).
    pub fn providers_needing_attention(&self) -> usize {
        self.providers
            .iter()
            .filter(|p| p["enabled"].as_bool().unwrap_or(true) && p["setup_state"] != "READY")
            .count()
    }

    fn list_len(&self) -> usize {
        match self.screen {
            Screen::ProviderSetup | Screen::Providers => self.providers.len(),
            Screen::ModelPicker => self.profiles.len() + self.models.len(),
            Screen::Recovery => self.recovery.len(),
            Screen::ContextOverview => self.overview_items().len(),
            Screen::SharedSkills => self.shared_skills.len(),
            Screen::SharedMcp => self.shared_mcp.len(),
            Screen::Tasks => self.tasks.len(),
            Screen::Milestones => self.milestones.len(),
            Screen::Plan => self.agents.len(),
            Screen::Branches => self.branches.len(),
            Screen::PerformanceProfile => PERFORMANCE.len(),
            _ => 0,
        }
    }

    // --- llamadas -----------------------------------------------------------

    fn agents_call(&self) -> Option<Call> {
        // Sin proyecto en la base, `agent.list` devolvería los de todos los proyectos.
        let project = self.project["project_id"].as_str()?;
        Some(call(
            Req::Agents,
            "agent.list",
            json!({ "project_id": project, "all": true }),
        ))
    }

    fn recovery_call(&self) -> Call {
        call(
            Req::Recovery,
            "recovery.list",
            json!({ "project_root": self.root() }),
        )
    }

    fn providers_call() -> Call {
        call(Req::Providers, "providers.list", json!({}))
    }

    fn status_call(&self) -> Call {
        call(
            Req::ProjectStatus,
            "project.status",
            json!({ "project_root": self.cwd }),
        )
    }

    /// La vista de agente que está en pantalla: la del chat o la de un agente.
    /// ¿Hay algo trabajando que se anima en pantalla? El loop redibuja rápido solo entonces.
    pub fn animating(&self) -> bool {
        self.screen == Screen::Chat && self.chat.as_ref().is_some_and(AgentView::busy)
    }

    /// Ticks de 1 s desde que arrancó la app (la animación de la mascota avanza con él).
    pub fn tick_count(&self) -> u64 {
        self.ticks
    }

    fn view(&self) -> Option<&AgentView> {
        if self.screen == Screen::Chat {
            self.chat.as_ref()
        } else {
            self.agent.as_ref()
        }
    }

    fn view_mut(&mut self) -> Option<&mut AgentView> {
        if self.screen == Screen::Chat {
            self.chat.as_mut()
        } else {
            self.agent.as_mut()
        }
    }

    /// Inspect y logs del chat, si existe.
    fn chat_calls(&self) -> Vec<Call> {
        let Some(chat) = &self.chat else {
            return Vec::new();
        };
        vec![
            call(Req::Inspect, "agent.inspect", json!({ "agent": chat.id })),
            call(
                Req::Logs,
                "agent.logs",
                json!({ "agent": chat.id, "limit": 200 }),
            ),
            // Las herramientas que va usando el agente: el proceso en vivo (P07.5.S7b).
            call(Req::Activity, "agent.activity", json!({ "agent": chat.id })),
        ]
    }

    fn available_models(&self) -> Vec<String> {
        self.models
            .iter()
            .filter(|m| m["available"].as_bool().unwrap_or(false))
            .filter_map(|m| m["id"].as_str().map(str::to_string))
            .collect()
    }

    /// Sin elección del usuario, el próximo mensaje va al modelo del chat o, si el chat no
    /// existe, al primero disponible. Con chat existente se espera a conocer su modelo: si no,
    /// un mensaje normal cambiaría de modelo sin que el usuario lo pida.
    fn default_chat_model(&mut self) {
        if self.chat_model.is_some() {
            return;
        }
        self.chat_model = match &self.chat {
            Some(c) => c.model().map(str::to_string),
            None => self.available_models().into_iter().next(),
        };
    }

    fn agent_call(&self, req: Req, method: &'static str) -> Option<Call> {
        let id = &self.view()?.id;
        let params = match req {
            Req::Logs => json!({ "agent": id, "limit": 200 }),
            _ => json!({ "agent": id }),
        };
        Some(call(req, method, params))
    }

    fn tab_call(&self) -> Option<Call> {
        match self.agent.as_ref()?.tab {
            Tab::Overview => None,
            Tab::Conversation => self.agent_call(Req::Logs, "agent.logs"),
            Tab::Activity => self.agent_call(Req::Activity, "agent.activity"),
            Tab::Changes => self.agent_call(Req::Diff, "agent.diff"),
            Tab::History => self.agent_call(Req::History, "agent.history"),
            Tab::Processes => self.agent_call(Req::Processes, "agent.processes"),
        }
    }

    /// Lo que muestra la pantalla actual, releído del daemon.
    fn refresh(&self) -> Vec<Call> {
        let mut calls = Vec::new();
        match self.screen {
            Screen::Providers | Screen::ProviderSetup => calls.push(Self::providers_call()),
            Screen::Recovery => {
                calls.push(self.recovery_call());
                calls.extend(self.agents_call());
            }
            Screen::Agent => {
                calls.extend(self.agent_call(Req::Inspect, "agent.inspect"));
                calls.extend(self.tab_call());
            }
            Screen::ModelPicker => {
                calls.push(call(Req::Models, "models.list", json!({})));
                calls.push(call(Req::Profiles, "profiles.list", json!({})));
            }
            Screen::ExplainRoute => calls.extend(self.agent_call(Req::Explain, "route.explain")),
            Screen::ContextOverview => {
                if let Some(id) = self.context_agent() {
                    calls.push(call(
                        Req::ContextInspect,
                        "context.inspect",
                        json!({ "agent_id": id }),
                    ));
                }
            }
            Screen::ContextObject => {
                if let Some(uri) = &self.ctx_uri {
                    calls.push(call(
                        Req::ContextRaw,
                        "context.raw",
                        json!({ "uri": uri, "project_root": self.root() }),
                    ));
                }
            }
            Screen::SharedSkills => calls.push(call(
                Req::SharedSkills,
                "skills.shared",
                json!({ "project_root": self.root() }),
            )),
            Screen::SharedMcp => calls.push(call(
                Req::SharedMcp,
                "mcp.list",
                json!({ "project_root": self.root() }),
            )),
            Screen::Stats => {
                calls.push(call(Req::ContextStats, "context.stats", json!({})));
                calls.push(call(Req::Usage, "usage.get", json!({ "days": 7 })));
            }
            Screen::Tasks => calls.push(call(
                Req::Tasks,
                "task.list",
                json!({ "project_root": self.root() }),
            )),
            Screen::TaskDetail => {
                calls.push(call(
                    Req::Tasks,
                    "task.list",
                    json!({ "project_root": self.root() }),
                ));
                if let Some(id) = self
                    .detail_task
                    .as_ref()
                    .and_then(|t| t["task_id"].as_str())
                {
                    calls.push(call(Req::TaskDeps, "task.deps", json!({ "task": id })));
                }
            }
            Screen::Milestones => calls.push(call(
                Req::Milestones,
                "milestone.list",
                json!({ "project_root": self.root() }),
            )),
            Screen::Plan => {
                calls.extend(self.agents_call());
                calls.push(call(
                    Req::Tasks,
                    "task.list",
                    json!({ "project_root": self.root() }),
                ));
            }
            Screen::Branches => calls.push(call(Req::GitBranches, "git.branches", json!({}))),
            Screen::GlobalStatus => calls.push(call(Req::UsageGlobal, "usage.global", json!({}))),
            Screen::System | Screen::PerformanceProfile => {
                calls.push(call(Req::System, "system.get", json!({})));
            }
            Screen::Validation => {
                if let Some(id) = &self.flow_agent {
                    calls.push(call(
                        Req::ValidationGet,
                        "validation.get",
                        json!({ "agent": id }),
                    ));
                }
            }
            Screen::MergePreflight | Screen::ConflictReview | Screen::ReviewResult => {
                if let Some(id) = &self.flow_agent {
                    calls.push(call(Req::MergeGet, "merge.get", json!({ "agent": id })));
                }
            }
            Screen::Chat => {
                // La barra lateral muestra los agentes vivos y la RAM.
                calls.extend(self.agents_call());
                calls.push(call(Req::System, "system.get", json!({})));
                if self.chat.is_none() {
                    calls.push(call(
                        Req::ChatGet,
                        "chat.get",
                        json!({ "project_root": self.root() }),
                    ));
                }
                if let Some(crate::orchester::Flow::Planning { agent }) = &self.orchester {
                    calls.push(call(
                        Req::OrchesterStatus,
                        "orchester.status",
                        json!({ "agent": agent, "project_root": self.root(), "delegate": true }),
                    ));
                }
                if self.models.is_empty() {
                    calls.push(call(Req::Models, "models.list", json!({})));
                }
                if self.skills.is_empty() {
                    for (req, provider) in [
                        (Req::SkillsAnthropic, "anthropic"),
                        (Req::SkillsOpenai, "openai"),
                    ] {
                        calls.push(call(
                            req,
                            "skills.list",
                            json!({ "provider": provider, "project_root": self.root() }),
                        ));
                    }
                }
                calls.extend(self.chat_calls());
            }
            Screen::Launch
            | Screen::NotARepo
            | Screen::FirstRun
            | Screen::NewAgent
            | Screen::Preview
            | Screen::Help => {}
        }
        calls
    }

    fn go(&mut self, screen: Screen) -> Vec<Call> {
        self.screen = screen;
        self.selected = 0;
        // La confirmación de borrado solo vive en la vista de ramas (P17.S6).
        self.branch_pending = None;
        self.refresh()
    }

    fn open_agent(&mut self, id: String) -> Vec<Call> {
        self.agent = Some(AgentView::new(id));
        self.go(Screen::Agent)
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice::Info(text.into()));
        self.notice_at = self.now_ms;
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice::Error(text.into()));
        self.notice_at = self.now_ms;
    }

    // --- mensajes -----------------------------------------------------------

    fn handle(&mut self, msg: Msg) -> Vec<Call> {
        match msg {
            Msg::Key(key) => {
                self.selection = None;
                self.key(key)
            }
            Msg::Reply(req, result) => self.reply(req, result),
            Msg::Event(topic, payload) => {
                if topic == "agent.process.output"
                    && let Some(a) = &mut self.agent
                    && let Some(text) = payload["text"].as_str()
                {
                    a.process_output.push_str(text);
                }
                self.dirty = true;
                Vec::new()
            }
            Msg::Tick(now) => {
                self.now_ms = now;
                self.ticks += 1;
                // Un aviso no se queda hasta la siguiente tecla: caduca solo.
                if self.notice.is_some() && now - self.notice_at > NOTICE_TTL_MS {
                    self.notice = None;
                    // Ya no se ve la frase que pedía confirmar: la confirmación caduca con ella.
                    self.chat_merge_armed = false;
                    self.dirty = true;
                }
                let poll = self.ticks.is_multiple_of(POLL_TICKS);
                if self.loaded() && self.connected && self.inflight == 0 && (self.dirty || poll) {
                    self.dirty = false;
                    return self.refresh();
                }
                Vec::new()
            }
            Msg::Resize => Vec::new(),
            Msg::Preview(p) => {
                self.preview = Some(p);
                self.preview_scroll = 0;
                Vec::new()
            }
            Msg::Paste(text) => {
                // Arrastrar un archivo a la terminal pega su ruta: se adjunta en vez de escribirse.
                if self.screen == Screen::Chat && self.attach_pasted(&text) {
                    return Vec::new();
                }
                if self.screen == Screen::Chat {
                    self.insert(&text.replace("\r\n", "\n").replace('\r', "\n"));
                }
                Vec::new()
            }
            Msg::Select(phase, x, y) => {
                match (phase, self.selection.as_mut()) {
                    (SelectPhase::Start, _) => {
                        self.selection = Some(Selection {
                            start: (x, y),
                            end: (x, y),
                            done: false,
                            copied: false,
                        });
                    }
                    (SelectPhase::Move, Some(sel)) if !sel.done => sel.end = (x, y),
                    // Un clic sin arrastrar no es una selección.
                    (SelectPhase::End, Some(sel)) if !sel.done => {
                        sel.end = (x, y);
                        if sel.start == sel.end {
                            self.selection = None;
                        } else {
                            sel.done = true;
                        }
                    }
                    _ => {}
                }
                Vec::new()
            }
            Msg::Scroll(n) => {
                // El contenido se mueve: la selección ya no apunta a lo mismo.
                self.selection = None;
                if self.screen == Screen::Chat {
                    self.scroll_chat(i32::from(n));
                }
                if let (Screen::Agent, Some(a)) = (self.screen, self.agent.as_mut()) {
                    scroll_view(a, -i32::from(n));
                }
                if self.screen == Screen::Preview {
                    self.preview_scroll = self
                        .preview_scroll
                        .saturating_add_signed(n.saturating_neg());
                }
                Vec::new()
            }
            Msg::Disconnected(why) => {
                self.connected = false;
                self.error(format!(
                    "Se perdió la conexión con el daemon ({why}). Sal con Ctrl+C y vuelve a abrir symphony."
                ));
                Vec::new()
            }
        }
    }

    fn reply(&mut self, req: Req, result: Result<Value, Failure>) -> Vec<Call> {
        let v = match result {
            Ok(v) => v,
            Err(f) => return self.failed(req, f),
        };
        let list = |key: &str| v[key].as_array().cloned().unwrap_or_default();
        match req {
            Req::ProjectStatus => {
                self.project = v;
                if self.screen != Screen::Launch {
                    return Vec::new();
                }
                if !self.project["is_repo"].as_bool().unwrap_or(false) {
                    self.screen = Screen::NotARepo;
                } else if self.initialized() {
                    let recovery = self.project["recovery_open"].as_i64().unwrap_or(0) > 0;
                    // Estado inconsistente → Recovery antes del Home (FLOW §4.1).
                    return self.go(if recovery {
                        Screen::Recovery
                    } else {
                        Screen::Chat
                    });
                } else if self.first_run.name.is_empty() {
                    self.first_run.name = self.project_name().to_string();
                }
            }
            Req::UiConfig => {
                // La config confirma o apaga; sin respuesta (error) queda el default del
                // entorno: no es motivo de aviso.
                let config_allows = v["animations"].as_bool().unwrap_or(true);
                self.ui_animations = mascot::allowed(config_allows, mascot::env_ok());
            }
            Req::ProjectInit => {
                self.info("Proyecto inicializado.");
                let next = if self.providers_needing_attention() > 0 {
                    self.after_setup = Screen::Chat;
                    Screen::ProviderSetup
                } else {
                    Screen::Chat
                };
                let mut calls = vec![self.status_call()];
                calls.extend(self.go(next));
                return calls;
            }
            Req::Providers => self.providers = list("providers"),
            Req::ProviderToggle => {
                let enabled = v["enabled"].as_bool().unwrap_or(true);
                self.info(format!(
                    "{} {}.",
                    v["id"].as_str().unwrap_or("proveedor"),
                    if enabled { "activado" } else { "desactivado" }
                ));
                return vec![Self::providers_call()];
            }
            Req::SkillsAnthropic => {
                self.skills.insert("anthropic".into(), list("skills"));
            }
            Req::SkillsOpenai => {
                self.skills.insert("openai".into(), list("skills"));
            }
            Req::Agents => self.agents = list("agents"),
            Req::Profiles => self.profiles = list("profiles"),
            Req::Explain => self.explain = Some(v.clone()),
            Req::Models => {
                self.models = list("models");
                self.default_chat_model();
            }
            Req::ChatGet => {
                if let Some(id) = v["agent_id"].as_str() {
                    self.chat = Some(AgentView::new(id.to_string()));
                    // El valor por defecto ya pudo fijarse sin chat: vale el del chat.
                    self.chat_model = None;
                    return self.chat_calls();
                }
            }
            Req::ChatCreate => {
                let Some(id) = v["agent_id"].as_str() else {
                    return Vec::new();
                };
                self.chat = Some(AgentView::new(id.to_string()));
                self.info("Chat iniciado en la rama symphony/chat.");
                return self.chat_calls();
            }
            Req::OrchesterPlan => {
                if let Some(id) = v["agent_id"].as_str() {
                    self.orchester = Some(crate::orchester::Flow::Planning {
                        agent: id.to_string(),
                    });
                    self.info(format!(
                        "Planeador {} escribiendo el plan…",
                        v["task_code"].as_str().unwrap_or("?")
                    ));
                }
            }
            Req::OrchesterStatus => {
                if let Some(e) = v["error"].as_str() {
                    self.orchester = None;
                    self.error(format!("El planeador falló: {e}"));
                } else if v["ready"].as_bool() == Some(true)
                    && let Some(crate::orchester::Flow::Planning { agent }) = self.orchester.clone()
                {
                    self.orchester = Some(crate::orchester::Flow::Review { agent, status: v });
                    self.info("Plan listo: Enter lanza los agentes · Esc lo descarta.");
                }
            }
            Req::OrchesterLaunch => {
                self.orchester = None;
                let n = v["agents"].as_array().map_or(0, Vec::len);
                self.info(format!("Lote lanzado: {n} agentes."));
                return self.refresh();
            }
            Req::Recovery => self.recovery = list("items"),
            Req::ContextInspect => self.ctx_overview = Some(v.clone()),
            Req::ContextRaw => self.ctx_object = Some(v.clone()),
            Req::SharedSkills => self.shared_skills = list("skills"),
            Req::SharedMcp => {
                self.shared_mcp = list("servers");
                self.shared_warnings = v["warnings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|w| w.as_str().map(str::to_string))
                    .collect();
            }
            Req::SharedToggle => {
                self.info("Listo: vale para los agentes que se creen o continúen desde ahora.");
                return self.refresh();
            }
            Req::ContextStats => self.ctx_stats = Some(v.clone()),
            Req::Usage => self.usage = Some(v.clone()),
            Req::Tasks => {
                self.tasks = list("tasks");
                // La tarea abierta se relee con el resto (su estado cambia).
                if let Some(id) = self
                    .detail_task
                    .as_ref()
                    .and_then(|t| t["task_id"].as_str())
                    && let Some(t) = self.tasks.iter().find(|t| t["task_id"] == id)
                {
                    self.detail_task = Some(t.clone());
                }
            }
            Req::TaskDeps => self.task_deps = Some(v.clone()),
            Req::Milestones => self.milestones = list("milestones"),
            Req::GitBranches => self.branches = list("branches"),
            Req::GitCheckout => {
                let branch = v["branch"].as_str().unwrap_or("?").to_string();
                self.branch_pending = None;
                self.info(format!("Cambiado a la rama `{branch}`."));
                // La rama nueva sale también en la barra de estado (project.status).
                let mut calls = vec![self.status_call()];
                calls.extend(self.refresh());
                return calls;
            }
            Req::GitDelete => {
                let branch = v["branch"].as_str().unwrap_or("?").to_string();
                self.branch_pending = None;
                self.info(format!("Rama `{branch}` borrada."));
                return self.refresh();
            }
            Req::UsageGlobal => self.global = Some(v.clone()),
            Req::System => self.system = Some(v.clone()),
            Req::MilestoneDecide => {
                self.info("Decisión registrada.");
                return self.refresh();
            }
            Req::MilestoneCreate => {
                self.info("Milestone creado.");
                return self.refresh();
            }
            Req::SuggestionResolve => {
                self.info(match v["status"].as_str() {
                    Some("ACCEPTED") => "Cambiado al modelo sugerido.",
                    Some("KEPT") => "Sigues con el modelo actual.",
                    Some("MUTED") => "No te sugeriré más cambios en este agente.",
                    _ => "Sugerencia resuelta.",
                });
                return self.refresh();
            }
            Req::PerformanceSet => {
                self.info(format!(
                    "Perfil {} aplicado: {} proceso(s) pesados a la vez.",
                    v["profile"].as_str().unwrap_or("?"),
                    v["heavy_slots_total"]
                ));
                return self.refresh();
            }
            Req::ValidationGet => self.validation = Some(v.clone()),
            Req::ValidationRun => {
                if v["passed"].as_bool().unwrap_or(false) {
                    self.info("La validación pasó.");
                } else {
                    self.error("La validación falló: revisa los checks.");
                }
                return self.refresh();
            }
            Req::MergeGet => self.merge = Some(v.clone()),
            Req::MergePrepare => {
                if v["ready"].as_bool().unwrap_or(false) {
                    self.info("Listo para integrar.");
                } else {
                    self.error("Hay bloqueos: revisa el preflight.");
                }
                return self.refresh();
            }
            Req::MergeAction => {
                self.info("Hecho.");
                return self.refresh();
            }
            Req::ReviewStart => {
                self.info("Review agent creado: el resultado aparece al terminar.");
                return self.refresh();
            }
            Req::ChatMerge => {
                let ahead = v["ahead"].as_u64().unwrap_or(0);
                let empty = Vec::new();
                let checks = v["checks"].as_array().unwrap_or(&empty);
                let review = checks.iter().find(|c| c["name"] == "review");
                if let Some(bad) = checks.iter().find(|c| c["status"] == "FAIL") {
                    self.error(format!(
                        "Integrar en main: {} — {}",
                        bad["name"].as_str().unwrap_or("?"),
                        bad["detail"].as_str().unwrap_or("")
                    ));
                } else if review.is_some_and(|r| r["status"] == "PASS") {
                    self.chat_merge_armed = true;
                    self.info(format!(
                        "{ahead} commit(s) listos para main, el revisor aprueba. Ctrl+G otra vez integra."
                    ));
                } else {
                    self.info(format!(
                        "{ahead} commit(s) por integrar en main. Revisión: {}. Ctrl+R la pide.",
                        review
                            .and_then(|r| r["detail"].as_str())
                            .unwrap_or("sin datos")
                    ));
                }
            }
            Req::ChatMergeReview => {
                self.info("Revisión pedida. Cuando termine, Ctrl+G muestra su veredicto.");
            }
            Req::ChatMergeIntegrate => {
                let commit = v["commit"].as_str().unwrap_or("?");
                self.info(format!(
                    "Chat integrado en main ({}).",
                    &commit[..commit.len().min(8)]
                ));
                return self.refresh();
            }
            Req::RecoveryAct => {
                self.info("Hecho.");
                return self.refresh();
            }
            Req::Create => {
                self.new_agent = NewAgent::default();
                self.info(format!("Agente #{} creado.", v["number"]));
                let mut calls = vec![self.status_call()];
                if let Some(id) = v["agent_id"].as_str() {
                    calls.extend(self.open_agent(id.to_string()));
                }
                return calls;
            }
            Req::Inspect => {
                if let Some(a) = self.view_mut() {
                    a.inspect = v;
                }
                self.default_chat_model();
            }
            Req::Logs => {
                let messages = list("messages");
                let partial = v["partial"].as_str().unwrap_or("").to_string();
                if let Some(a) = self.view_mut() {
                    a.messages = messages;
                    a.partial = partial;
                }
            }
            Req::Activity => {
                let items = list("items");
                if let Some(a) = self.view_mut() {
                    a.activity = items;
                }
            }
            Req::Diff => {
                if let Some(a) = &mut self.agent {
                    a.diff = v["diff"].as_str().unwrap_or("").to_string();
                }
            }
            Req::History => {
                if let Some(a) = &mut self.agent {
                    a.history = v;
                }
            }
            Req::Processes => {
                if let Some(a) = &mut self.agent {
                    a.processes = v;
                }
            }
            Req::Control | Req::Switch => {
                if let Some(state) = v["state"].as_str() {
                    self.info(format!("Agente {}.", state_phrase(state)));
                } else if let Some(model) = v["model"].as_str() {
                    self.info(format!("Executor cambiado a {model}."));
                }
                return self.refresh();
            }
            Req::Export => {
                let path = v["path"].as_str().unwrap_or("?");
                self.info(format!("Conversación exportada: {path}"));
            }
            Req::Interrupt => {
                self.info("Turno interrumpido. El chat sigue: escribe lo siguiente.");
                return self.refresh();
            }
            Req::Send => {
                self.info(if v["queued"] == true {
                    "En cola: entra en cuanto termine este turno (Esc lo adelanta)."
                } else {
                    "Mensaje enviado."
                });
                return self.refresh();
            }
            Req::Attach => {
                let cli = v["cli"].as_str().unwrap_or("el CLI");
                if v["opened"].as_bool().unwrap_or(false) {
                    self.info(format!("Sesión abierta en {cli} en una terminal nueva."));
                } else {
                    self.error(format!(
                        "No pude abrir una terminal ({}). Córrelo a mano: {}",
                        v["error"].as_str().unwrap_or("?"),
                        v["command"].as_str().unwrap_or("")
                    ));
                }
                return self.refresh();
            }
        }
        Vec::new()
    }

    fn failed(&mut self, req: Req, f: Failure) -> Vec<Call> {
        if f.code == "disconnected" {
            return self.handle(Msg::Disconnected(f.message));
        }
        match (req, f.code.as_str()) {
            // FLOW §6: sin proveedores elegibles → Provider Setup sin perder la tarea.
            // `config.ui` es opcional: si falla, la mascota queda según el entorno.
            (Req::UiConfig, _) => Vec::new(),
            // `/orchester` (P19.S5): si el planeador no arranca o falla, se sale del flujo; si falla
            // el lanzamiento, el plan sigue a la vista para reintentar o descartar.
            (Req::OrchesterPlan | Req::OrchesterStatus, _) => {
                self.orchester = None;
                self.error(f.message);
                Vec::new()
            }
            (Req::OrchesterLaunch, _) => {
                self.error(f.message);
                Vec::new()
            }
            (Req::Create, "no_eligible_provider") => {
                self.error(format!(
                    "{} Habilita un proveedor y vuelve: la tarea sigue escrita.",
                    f.message
                ));
                self.after_setup = Screen::NewAgent;
                self.go(Screen::ProviderSetup)
            }
            (Req::Create, "exact_model_unavailable") => {
                self.error(format!(
                    "{} Elige otro modelo, decide después o Esc para cancelar.",
                    f.message
                ));
                Vec::new()
            }
            // 37 (P17.S6): la rama no está integrada; sin una segunda confirmación no se fuerza.
            (Req::GitDelete, "branch_not_merged") => {
                let branch = f.message.clone();
                self.branch_pending = Some(PendingDelete {
                    branch: branch.clone(),
                    step: crate::branches::DeleteStep::Force,
                });
                self.error(crate::branches::not_merged_notice(&branch));
                Vec::new()
            }
            _ => {
                self.error(f.message);
                Vec::new()
            }
        }
    }

    // --- teclado -------------------------------------------------------------

    fn key(&mut self, key: KeyEvent) -> Vec<Call> {
        // Salto de línea de un pegado (`spawn_input`): solo el chat lo escribe; en el resto es Enter.
        if key.code == KeyCode::Char('\n') && self.screen != Screen::Chat {
            return self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        let quit_armed = std::mem::take(&mut self.quit_armed);
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            // En el chat, un Ctrl+C suelto no cierra: borra lo escrito o pide repetirlo.
            if self.screen != Screen::Chat || quit_armed || !self.connected {
                self.quit = true;
            } else if self.chat_input.is_empty() {
                self.quit_armed = true;
                self.info("Ctrl+C otra vez para salir. Los agentes siguen trabajando.");
            } else {
                self.set_input(String::new());
            }
            return Vec::new();
        }
        // Una tecla nueva reemplaza el aviso anterior.
        self.notice = None;
        // «Ctrl+G otra vez integra» solo vale dentro del chat y sin otra tecla en medio.
        if self.screen != Screen::Chat {
            self.chat_merge_armed = false;
        }
        // En el chat `?` es ayuda solo con el cuadro vacío: si no, no se podría preguntar nada.
        let asks_help = key.code == KeyCode::F(1)
            || (key.code == KeyCode::Char('?')
                && (self.screen != Screen::Chat || self.chat_input.is_empty())
                && !matches!(
                    self.screen,
                    Screen::Agent | Screen::FirstRun | Screen::NewAgent | Screen::ProviderSetup
                ));
        if asks_help && self.screen != Screen::Help {
            self.help_from = Some(self.screen);
            self.screen = Screen::Help;
            return Vec::new();
        }
        match self.screen {
            Screen::Launch => self.launch_key(key),
            Screen::NotARepo => {
                if matches!(key.code, KeyCode::Char('q') | KeyCode::Esc | KeyCode::Enter) {
                    self.quit = true;
                }
                Vec::new()
            }
            Screen::FirstRun => self.first_run_key(key),
            Screen::ProviderSetup | Screen::Providers => self.providers_key(key),
            Screen::Chat => self.chat_key(key),
            Screen::NewAgent => self.new_agent_key(key),
            Screen::ModelPicker => self.picker_key(key),
            Screen::ExplainRoute => self.explain_key(key),
            Screen::Agent => self.agent_key(key),
            Screen::Recovery => self.recovery_key(key),
            Screen::ContextOverview => self.overview_key(key),
            Screen::ContextObject => self.object_key(key),
            Screen::SharedSkills | Screen::SharedMcp => self.shared_key(key),
            Screen::Stats => self.stats_key(key),
            Screen::Tasks => self.tasks_key(key),
            Screen::TaskDetail => self.task_detail_key(key),
            Screen::Milestones => self.milestones_key(key),
            Screen::Plan => self.plan_key(key),
            Screen::Branches => self.branches_key(key),
            Screen::GlobalStatus => self.global_key(key),
            Screen::System => self.system_key(key),
            Screen::PerformanceProfile => self.perf_key(key),
            Screen::Validation => self.validation_key(key),
            Screen::MergePreflight => self.merge_key(key),
            Screen::ConflictReview => self.conflict_key(key),
            Screen::ReviewResult => self.review_key(key),
            Screen::Help => self.help_key(key),
            Screen::Preview => self.preview_key(key),
        }
    }

    fn move_selection(&mut self, key: KeyCode) -> bool {
        let len = self.list_len();
        match key {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < len {
                    self.selected += 1;
                }
                true
            }
            _ => false,
        }
    }

    fn launch_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if !self.loaded() || self.initialized() {
            if key.code == KeyCode::Char('q') {
                self.quit = true;
            }
            return Vec::new();
        }
        match key.code {
            KeyCode::Char('i') | KeyCode::Enter => {
                self.screen = Screen::FirstRun;
                Vec::new()
            }
            KeyCode::Char('o') => self.go(Screen::Chat),
            KeyCode::Char('q') | KeyCode::Esc => {
                self.quit = true;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Ruta de un archivo que nombró el usuario: absoluta, del proyecto o del worktree del chat
    /// (donde quedan los archivos que crea el agente).
    fn find_file(&self, name: &str) -> Option<std::path::PathBuf> {
        let name = name
            .trim()
            .trim_matches(['"', '\''])
            .trim_start_matches('@');
        let worktree = self
            .chat
            .as_ref()
            .and_then(|c| c.inspect["worktree"]["path"].as_str());
        [worktree, Some(self.root())]
            .into_iter()
            .flatten()
            .map(|base| std::path::Path::new(base).join(name))
            .find(|p| p.is_file())
    }

    fn attach_pasted(&mut self, text: &str) -> bool {
        let name = text.trim().trim_matches(['"', '\'']);
        let path = std::path::Path::new(name);
        let ok = !name.contains('\n')
            && path.is_absolute()
            && crate::preview::is_attachable(path)
            && path.is_file();
        if ok {
            self.attach(name.to_string());
        }
        ok
    }

    /// La consola de Windows no avisa que algo se pegó: un archivo arrastrado llega tecla por tecla.
    /// Al completarse al final del cuadro la ruta absoluta de un archivo que existe, pasa a adjunto.
    fn absorb_dropped_file(&mut self) {
        if self.chat_back > 0 || self.chat_input.starts_with('/') && !cfg!(unix) {
            return;
        }
        let input = self.chat_input.as_str();
        let start = match input.strip_suffix('"') {
            Some(open) => open.rfind('"'),
            None => Some(input.rfind(char::is_whitespace).map_or(0, |i| i + 1)),
        };
        let Some(start) = start else { return };
        let token = input[start..].to_string();
        if token.len() > 4 && self.attach_pasted(&token) {
            self.chat_input.truncate(start);
        }
    }

    fn attach(&mut self, path: String) {
        if !self.attachments.contains(&path) {
            self.attachments.push(path);
        }
        self.info("Adjuntado: va con el próximo mensaje (Esc con el cuadro vacío lo quita).");
    }

    fn open_preview(&mut self, name: &str) -> Vec<Call> {
        match self.find_file(name) {
            Some(path) => {
                self.preview = None;
                self.preview_request = Some(path);
                self.screen = Screen::Preview;
            }
            None => self.error(format!("No encontré «{name}».")),
        }
        Vec::new()
    }

    fn preview_key(&mut self, key: KeyEvent) -> Vec<Call> {
        let by = match key.code {
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::PageUp => -15,
            KeyCode::PageDown => 15,
            KeyCode::Char('o') => {
                if let Some(p) = &self.preview {
                    match crate::preview::open_in_system(&p.path) {
                        Ok(()) => self.info("Abierto con el programa del sistema."),
                        Err(e) => self.error(format!("No se pudo abrir: {e}")),
                    }
                }
                0
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.preview = None;
                return self.go(Screen::Chat);
            }
            _ => 0,
        };
        self.preview_scroll = self.preview_scroll.saturating_add_signed(by);
        Vec::new()
    }

    fn help_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if matches!(
            key.code,
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?')
        ) {
            self.screen = self.help_from.take().unwrap_or(Screen::Chat);
        }
        Vec::new()
    }

    fn first_run_key(&mut self, key: KeyEvent) -> Vec<Call> {
        let root = self.root().to_string();
        let f = &mut self.first_run;
        match key.code {
            KeyCode::Esc => self.screen = Screen::Launch,
            KeyCode::Up | KeyCode::BackTab => f.field = cycle(f.field, 4, false),
            KeyCode::Down | KeyCode::Tab => f.field = cycle(f.field, 4, true),
            KeyCode::Left | KeyCode::Right => {
                let fwd = key.code == KeyCode::Right;
                match f.field {
                    1 => f.performance = cycle(f.performance, PERFORMANCE.len(), fwd),
                    2 => f.failover = cycle(f.failover, FAILOVER.len(), fwd),
                    _ => {}
                }
            }
            KeyCode::Backspace if f.field == 0 => {
                f.name.pop();
            }
            KeyCode::Char(c) if f.field == 0 => f.name.push(c),
            KeyCode::Enter if f.field < 3 => f.field += 1,
            KeyCode::Enter => {
                return vec![call(
                    Req::ProjectInit,
                    "project.init",
                    json!({
                        "project_root": root,
                        "name": f.name.trim(),
                        "performance": PERFORMANCE[f.performance].0,
                        "failover": FAILOVER[f.failover].0,
                    }),
                )];
            }
            _ => {}
        }
        Vec::new()
    }

    fn providers_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if self.move_selection(key.code) {
            return Vec::new();
        }
        match key.code {
            KeyCode::Char('r') => {
                self.info("Detectando CLIs…");
                vec![call(Req::Providers, "providers.refresh", json!({}))]
            }
            KeyCode::Char('d') => {
                let Some(p) = self.providers.get(self.selected) else {
                    return Vec::new();
                };
                vec![call(
                    Req::ProviderToggle,
                    "provider.set_enabled",
                    json!({ "id": p["id"], "enabled": !p["enabled"].as_bool().unwrap_or(true) }),
                )]
            }
            KeyCode::Enter | KeyCode::Char('c') | KeyCode::Esc
                if self.screen == Screen::ProviderSetup =>
            {
                let next = self.after_setup;
                self.go(next)
            }
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }

    /// Positivo = hacia atrás en el historial; nunca pasa del tope ni baja de 0.
    fn scroll_chat(&mut self, delta: i32) {
        let to = i32::from(self.chat_scroll).saturating_add(delta);
        self.chat_scroll = to.clamp(0, i32::from(self.chat_max.get())) as u16;
    }

    /// Proveedor (`anthropic`/`openai`) del modelo elegido para el próximo mensaje.
    fn chat_provider(&self) -> Option<&str> {
        let id = self.chat_model.as_deref()?;
        self.models
            .iter()
            .find(|m| m["id"] == id)
            .and_then(|m| m["provider_id"].as_str())
    }

    /// Prefijo con el que el proveedor invoca una skill: `/` en Claude, `$` en Codex.
    pub fn skill_prefix(&self) -> Option<char> {
        match self.chat_provider()? {
            "anthropic" => Some('/'),
            "openai" => Some('$'),
            _ => None,
        }
    }

    /// Lo que ofrece el desplegable para lo que se está escribiendo, con su título:
    /// - `/…` al inicio: comandos de Symphony y, con Claude, sus skills.
    /// - `/agente …`: los agentes vivos por nombre.
    /// - `$…` al inicio con Codex: sus skills.
    /// - una palabra que empieza con `@`: archivos del proyecto.
    ///
    /// Vacío si no hay nada que completar o si se cerró con Esc (hasta que cambie lo escrito).
    pub fn completions(&self) -> (String, Vec<Completion>) {
        let input = self.chat_input.as_str();
        // Con el cursor en medio del texto se está corrigiendo, no completando.
        if self.chat_back > 0 {
            return (String::new(), Vec::new());
        }
        if let Some(rest) = input.strip_prefix("/modelo ")
            && self.skill_dismissed.as_deref() != Some(input)
        {
            let needle = rest.trim().to_lowercase();
            let mut models = self.model_completions();
            // Cada palabra filtra: «opus claude» encuentra `claude/opus`.
            models.retain(|c| {
                let label = c.label.to_lowercase();
                needle.split_whitespace().all(|w| label.contains(w))
            });
            return ("Modelo del próximo mensaje".into(), models);
        }
        if self.skill_dismissed.as_deref() == Some(input) || input.ends_with(char::is_whitespace) {
            return (String::new(), Vec::new());
        }
        let token = input.rsplit(char::is_whitespace).next().unwrap_or("");
        let first_word = !input.contains(char::is_whitespace);
        let ranked = |mut v: Vec<Completion>, needle: &str| {
            let needle = needle.to_lowercase();
            v.retain(|c| c.label.to_lowercase().contains(&needle));
            v.sort_by_key(|c| !c.label.to_lowercase().starts_with(&needle));
            v
        };
        let skills = |provider: &str, prefix: char| -> Vec<Completion> {
            self.skills
                .get(provider)
                .map(|list| {
                    list.iter()
                        .map(|s| {
                            let name = s["name"].as_str().unwrap_or("").to_string();
                            Completion {
                                insert: format!("{prefix}{name}"),
                                label: name,
                                desc: s["description"].as_str().unwrap_or("").to_string(),
                                command: false,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let wants_file = ["/ver ", "/adjuntar "].iter().any(|c| input.starts_with(c));
        if let Some(name) = token.strip_prefix('@').or(wants_file.then_some(token)) {
            let files: Vec<Completion> = self
                .files
                .iter()
                .filter(|f| f.to_lowercase().contains(&name.to_lowercase()))
                .take(200)
                .map(|f| Completion {
                    insert: format!("@{f}"),
                    label: f.clone(),
                    desc: String::new(),
                    command: false,
                })
                .collect();
            // Primero los que empiezan igual en el nombre del archivo, luego por ruta corta.
            let mut files = ranked(files, name);
            let base = |c: &Completion| {
                let b = c.label.rsplit('/').next().unwrap_or("").to_lowercase();
                !b.starts_with(&name.to_lowercase())
            };
            files.sort_by_key(|c| (base(c), c.label.len()));
            return ("Archivos del proyecto".into(), files);
        }
        if let Some(rest) = input
            .strip_prefix("/agente ")
            .or_else(|| input.strip_prefix("/agent "))
            && !rest.contains(char::is_whitespace)
        {
            let agents: Vec<Completion> = self
                .live_agents()
                .into_iter()
                .map(|a| Completion {
                    insert: format!(
                        "{} {}",
                        input.split_whitespace().next().unwrap_or("/agente"),
                        a["name"].as_str().unwrap_or("")
                    ),
                    label: a["name"].as_str().unwrap_or("").to_string(),
                    desc: a["task_title"].as_str().unwrap_or("").to_string(),
                    command: true,
                })
                .collect();
            return ("Agentes".into(), ranked(agents, rest));
        }
        if !first_word {
            return (String::new(), Vec::new());
        }
        if let Some(word) = input.strip_prefix('/') {
            let mut all: Vec<Completion> = CHAT_COMMANDS
                .iter()
                .map(|(name, desc)| Completion {
                    insert: format!("/{name}"),
                    label: (*name).to_string(),
                    desc: (*desc).to_string(),
                    command: true,
                })
                .collect();
            if self.skill_prefix() == Some('/') {
                all.extend(skills("anthropic", '/'));
            }
            let title = if self.skill_prefix() == Some('/') {
                "Comandos de Symphony y skills de Claude"
            } else {
                "Comandos de Symphony"
            };
            return (title.into(), ranked(all, word));
        }
        if let Some(word) = input.strip_prefix('$')
            && self.skill_prefix() == Some('$')
        {
            return (
                "Skills de Codex".into(),
                ranked(skills("openai", '$'), word),
            );
        }
        (String::new(), Vec::new())
    }

    /// Agentes vivos del proyecto (sin el chat), para la barra lateral y `/agente`.
    pub fn live_agents(&self) -> Vec<&Value> {
        self.agents
            .iter()
            .filter(|a| !is_finished(a) && a["task_code"] != "CHAT")
            .collect()
    }

    /// Cambia la palabra que se escribe por la opción elegida, con un espacio detrás.
    fn complete_with(&mut self, c: &Completion) {
        let keep = self
            .chat_input
            .rfind(char::is_whitespace)
            .map_or(0, |i| i + 1);
        // `/agente x` reemplaza la línea entera; el resto, solo la última palabra.
        let start = if c.insert.contains(' ') { 0 } else { keep };
        self.chat_input.truncate(start);
        self.chat_input.push_str(&c.insert);
        self.chat_input.push(' ');
        self.chat_back = 0;
        self.skill_sel = 0;
    }

    /// Lo último que dijo el agente en el chat (para copiarlo).
    fn last_reply(&self) -> Option<String> {
        self.chat
            .as_ref()?
            .messages
            .iter()
            .rev()
            .find(|m| m["role"] == "ASSISTANT")
            .and_then(|m| m["content"].as_str())
            .map(str::to_string)
    }

    // --- el cuadro de mensaje ---------------------------------------------

    fn set_input(&mut self, text: String) {
        self.chat_input = text;
        self.chat_back = 0;
        self.skill_sel = 0;
        self.recall = None;
    }

    /// Posición del cursor en bytes.
    pub fn cursor(&self) -> usize {
        let s = &self.chat_input;
        let from_end = self.chat_back.min(s.chars().count());
        s.char_indices()
            .rev()
            .nth(from_end.wrapping_sub(1))
            .map_or(s.len(), |(i, _)| i)
    }

    fn insert(&mut self, text: &str) {
        let at = self.cursor();
        self.chat_input.insert_str(at, text);
        self.skill_sel = 0;
        self.recall = None;
        self.absorb_dropped_file();
    }

    /// Dónde empieza la palabra que está a la izquierda del cursor.
    fn word_left(&self) -> usize {
        let left = &self.chat_input[..self.cursor()];
        left.trim_end()
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8())
    }

    fn move_to(&mut self, byte: usize) {
        self.chat_back = self.chat_input[byte..].chars().count();
    }

    fn delete_from(&mut self, start: usize) {
        let end = self.cursor();
        self.chat_input.replace_range(start..end, "");
        self.skill_sel = 0;
        self.recall = None;
    }

    /// Teclas de edición del cuadro. `false` si la tecla no edita.
    fn edit_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let at = self.cursor();
        let line_start = self.chat_input[..at].rfind('\n').map_or(0, |i| i + 1);
        match key.code {
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.insert("\n");
            }
            KeyCode::Char('j') if ctrl => self.insert("\n"),
            KeyCode::Char('w') if ctrl => self.delete_from(self.word_left()),
            KeyCode::Backspace if ctrl || alt => self.delete_from(self.word_left()),
            KeyCode::Char('u') if ctrl => self.delete_from(line_start),
            KeyCode::Char('a') if ctrl => self.move_to(line_start),
            KeyCode::Home => self.move_to(line_start),
            KeyCode::End => {
                let end = self.chat_input[at..]
                    .find('\n')
                    .map_or(self.chat_input.len(), |i| at + i);
                self.move_to(end);
            }
            KeyCode::Left if ctrl => self.move_to(self.word_left()),
            KeyCode::Right if ctrl => {
                let right = &self.chat_input[at..];
                let word = right.len() - right.trim_start().len();
                let end = right[word..]
                    .find(char::is_whitespace)
                    .map_or(self.chat_input.len(), |i| at + word + i);
                self.move_to(end);
            }
            KeyCode::Left => {
                self.chat_back = (self.chat_back + 1).min(self.chat_input.chars().count());
            }
            KeyCode::Right => self.chat_back = self.chat_back.saturating_sub(1),
            KeyCode::Backspace => {
                if let Some((i, _)) = self.chat_input[..at].char_indices().next_back() {
                    self.delete_from(i);
                }
            }
            KeyCode::Delete => {
                if self.chat_back > 0 {
                    self.chat_input.remove(at);
                    self.chat_back -= 1;
                }
            }
            KeyCode::Char(c) if !ctrl => self.insert(c.encode_utf8(&mut [0; 4])),
            _ => return false,
        }
        true
    }

    /// Los mensajes propios del chat, del más nuevo al más viejo y sin repetidos seguidos.
    fn sent(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self
            .chat
            .iter()
            .flat_map(|c| c.messages.iter().rev())
            .filter(|m| m["role"] == "USER")
            .filter_map(|m| m["content"].as_str())
            .filter(|t| !t.starts_with(crate::ui::HANDOFF_PROMPT))
            .collect();
        out.dedup();
        out
    }

    /// ↑ trae el mensaje anterior; ↓ vuelve hacia lo que se estaba escribiendo.
    fn recall(&mut self, older: bool) {
        let (next, draft) = match (self.recall.take(), older) {
            (None, true) => (Some(0), self.chat_input.clone()),
            (None, false) => return,
            (Some((i, d)), true) => (Some(i + 1), d),
            (Some((i, d)), false) => (i.checked_sub(1), d),
        };
        let sent = self.sent();
        let Some(i) = next else {
            return self.set_input(draft);
        };
        let Some(i) = (!sent.is_empty()).then(|| i.min(sent.len() - 1)) else {
            return;
        };
        let text = sent[i].to_string();
        self.set_input(text);
        self.recall = Some((i, draft));
    }

    /// Modelos utilizables para el buscador, con la cuota que se conoce de cada proveedor.
    fn model_completions(&self) -> Vec<Completion> {
        self.models
            .iter()
            .filter(|m| m["available"].as_bool().unwrap_or(false))
            .filter_map(|m| {
                let id = m["id"].as_str()?;
                let provider = m["provider_id"].as_str().unwrap_or("");
                let mark = if self.chat_model.as_deref() == Some(id) {
                    "actual · "
                } else {
                    ""
                };
                let quota = self
                    .quota_left(provider)
                    .map_or_else(|| "cuota sin dato".to_string(), |q| format!("cuota {q} %"));
                Some(Completion {
                    insert: format!("/modelo {id}"),
                    label: id.to_string(),
                    desc: format!("{mark}{quota}"),
                    command: true,
                })
            })
            .collect()
    }

    /// Cuota restante (%) de un proveedor: la real si se consultó, si no la de su salud.
    pub fn quota_left(&self, provider: &str) -> Option<i64> {
        let p = self.providers.iter().find(|p| p["id"] == provider)?;
        p["quota"]["min_remaining_pct"]
            .as_f64()
            .or_else(|| p["health"]["remaining"].as_f64().map(|r| r * 100.0))
            .map(|q| q.round() as i64)
    }

    fn chat_key(&mut self, key: KeyEvent) -> Vec<Call> {
        // Integrar a `main` pide dos veces Ctrl+G seguidas, sin otra tecla en medio.
        let armed = std::mem::take(&mut self.chat_merge_armed);
        if !key.modifiers.contains(KeyModifiers::CONTROL)
            && let Some(calls) = self.orchester_key(key)
        {
            return calls;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if self.edit_key(key) {
                return Vec::new();
            }
            if key.code == KeyCode::Char('g') {
                let root = self.root().to_string();
                return vec![if armed {
                    call(
                        Req::ChatMergeIntegrate,
                        "chat.merge.integrate",
                        json!({ "project_root": root, "confirm": true }),
                    )
                } else {
                    call(
                        Req::ChatMerge,
                        "chat.merge.prepare",
                        json!({ "project_root": root }),
                    )
                }];
            }
            for (c, action) in [('t', "switch"), ('k', "keep"), ('n', "mute")] {
                if key.code == KeyCode::Char(c) {
                    let call = self
                        .chat
                        .as_ref()
                        .and_then(|v| v.resolve_suggestion(action));
                    if call.is_none() {
                        self.info("No hay una sugerencia de modelo pendiente.");
                    }
                    return call.into_iter().collect();
                }
            }
            // Barra lateral: Ctrl+↑/↓ elige un agente y Ctrl+O lo abre.
            let live = self.live_agents().len();
            match key.code {
                KeyCode::Up => {
                    self.side_sel = self.side_sel.min(live.saturating_sub(1)).saturating_sub(1);
                    return Vec::new();
                }
                KeyCode::Down => {
                    self.side_sel = (self.side_sel + 1).min(live.saturating_sub(1));
                    return Vec::new();
                }
                KeyCode::Char('o') => {
                    let id = self
                        .live_agents()
                        .get(self.side_sel)
                        .and_then(|a| a["agent_id"].as_str())
                        .map(str::to_string);
                    return match id {
                        Some(id) => self.open_agent(id),
                        None => {
                            self.info("No hay agentes trabajando.");
                            Vec::new()
                        }
                    };
                }
                _ => {}
            }
            if key.code == KeyCode::Char('r') {
                return vec![call(
                    Req::ChatMergeReview,
                    "chat.merge.review",
                    json!({ "project_root": self.root() }),
                )];
            }
            if key.code == KeyCode::Char('e') {
                return self
                    .chat
                    .as_ref()
                    .map(|c| call(Req::Export, "agent.export", json!({ "agent": c.id })))
                    .into_iter()
                    .collect();
            }
            if key.code == KeyCode::Char('y') {
                match self.last_reply() {
                    Some(t) => self.copy = Some(t),
                    None => self.error("Todavía no hay una respuesta del agente que copiar."),
                }
            }
            return Vec::new();
        }
        let (_, matches) = self.completions();
        if !matches.is_empty() {
            let last = matches.len() - 1;
            let chosen = matches[self.skill_sel.min(last)].clone();
            match key.code {
                KeyCode::Up => {
                    self.skill_sel = self.skill_sel.min(last).saturating_sub(1);
                    return Vec::new();
                }
                KeyCode::Down => {
                    self.skill_sel = (self.skill_sel + 1).min(last);
                    return Vec::new();
                }
                KeyCode::Right | KeyCode::Tab if self.chat_back == 0 => {
                    self.complete_with(&chosen);
                    return Vec::new();
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    // Enter elige; si es un comando de Symphony sin argumentos, además lo corre.
                    self.complete_with(&chosen);
                    let line = self.chat_input.trim().to_string();
                    let needs_args = COMMANDS_WITH_ARGS.contains(&line.trim_start_matches('/'));
                    if chosen.command && !needs_args {
                        return self.chat_send();
                    }
                    return Vec::new();
                }
                KeyCode::Esc => {
                    // Buscador de modelos abierto con Tab: vuelve a lo que se estaba escribiendo.
                    match self.draft.take() {
                        Some(draft) => self.set_input(draft),
                        None => self.skill_dismissed = Some(self.chat_input.clone()),
                    }
                    return Vec::new();
                }
                _ => {}
            }
        }
        if key.code == KeyCode::Enter && !key.modifiers.is_empty() && self.edit_key(key) {
            return Vec::new();
        }
        match key.code {
            KeyCode::F(2) => {
                self.mouse = !self.mouse;
                self.info(if self.mouse {
                    "Rueda del ratón activada."
                } else {
                    "Modo selección: selecciona y copia con el ratón; la rueda no desplaza (F2 para volver)."
                });
            }
            // Esc: borra lo escrito; con el cuadro vacío, corta el turno en curso.
            KeyCode::Esc if !self.chat_input.is_empty() => {
                let draft = self.draft.take().unwrap_or_default();
                self.set_input(draft);
            }
            KeyCode::Esc if !self.attachments.is_empty() => self.attachments.clear(),
            KeyCode::Esc => {
                if let Some(c) = self.chat.as_ref().filter(|c| c.busy()) {
                    let interrupt =
                        call(Req::Interrupt, "agent.interrupt", json!({ "agent": c.id }));
                    self.info("Interrumpiendo…");
                    return vec![interrupt];
                }
            }
            KeyCode::Enter => return self.chat_send(),
            // Tab busca un modelo por nombre; lo que se estaba escribiendo vuelve al elegir.
            KeyCode::Tab => {
                let draft = std::mem::take(&mut self.chat_input);
                self.set_input("/modelo ".into());
                self.draft = Some(draft);
            }
            KeyCode::BackTab => {
                let models = self.available_models();
                if !models.is_empty() {
                    let at = self
                        .chat_model
                        .as_ref()
                        .and_then(|m| models.iter().position(|x| x == m));
                    let next = at.map_or(0, |i| cycle(i, models.len(), true));
                    self.chat_model = models.get(next).cloned();
                }
            }
            // Leyendo hacia atrás, las flechas desplazan; al final, traen los mensajes propios.
            KeyCode::Up if self.chat_scroll > 0 => self.scroll_chat(1),
            KeyCode::Down if self.chat_scroll > 0 => self.scroll_chat(-1),
            KeyCode::Up => self.recall(true),
            KeyCode::Down => self.recall(false),
            KeyCode::PageUp => self.scroll_chat(10),
            KeyCode::PageDown => self.scroll_chat(-10),
            _ => {
                self.edit_key(key);
            }
        }
        Vec::new()
    }

    /// Enter en el chat: el primer mensaje crea el chat; los siguientes se mandan, y si el
    /// modelo elegido (Tab) no es el del chat, cambian de executor llevando el mensaje.
    fn chat_send(&mut self) -> Vec<Call> {
        let text = self.chat_input.trim().to_string();
        if text.is_empty() {
            return Vec::new();
        }
        if let Some(task) = crate::orchester::parse_command(&text) {
            return self.orchester_start(task.to_string());
        }
        // `/comando …` de Symphony se corre aquí; cualquier otro `/…` (una skill) va al modelo.
        if let Some(line) = text.strip_prefix('/') {
            let cmd = line.split_whitespace().next().unwrap_or("");
            if CHAT_COMMANDS.iter().any(|(name, _)| *name == cmd) || COMMAND_ALIASES.contains(&cmd)
            {
                self.set_input(String::new());
                return self.run_command(line);
            }
        }
        let model = self.chat_model.clone();
        let files = self.attachments.clone();
        let next = match &self.chat {
            None => {
                let Some(model) = model else {
                    self.error(
                        "No hay modelos disponibles: habilita un proveedor con /proveedores.",
                    );
                    return Vec::new();
                };
                call(
                    Req::ChatCreate,
                    "agent.create",
                    json!({
                        "title": text,
                        "project_root": self.root(),
                        "model": model,
                        "failover": "ANY",
                        "chat": true,
                        "attachments": files,
                    }),
                )
            }
            Some(chat) => match model.filter(|m| Some(m.as_str()) != chat.model()) {
                Some(m) => {
                    // `agent.switch` no lleva adjuntos: el modelo nuevo los lee por su ruta.
                    let message = files
                        .iter()
                        .fold(text, |t, f| format!("{t}\nArchivo adjunto: {f}"));
                    call(
                        Req::Switch,
                        "agent.switch",
                        json!({ "agent": chat.id, "model": m, "message": message }),
                    )
                }
                None => call(
                    Req::Send,
                    "agent.send",
                    json!({ "agent": chat.id, "text": text, "attachments": files }),
                ),
            },
        };
        self.set_input(String::new());
        self.attachments.clear();
        self.chat_scroll = 0;
        vec![next]
    }

    /// `/orchester <qué>` (P19.S5): un planeador escribe el plan; no se ejecuta nada hasta que el
    /// usuario lo apruebe con Enter.
    fn orchester_start(&mut self, task: String) -> Vec<Call> {
        if task.is_empty() {
            self.error("Uso: /orchester <qué orquestar>");
            return Vec::new();
        }
        if self.orchester.is_some() {
            self.error("Ya hay un /orchester en curso: Enter lo lanza (con el plan listo) o Esc lo descarta.");
            return Vec::new();
        }
        self.set_input(String::new());
        self.info("Planeando… no se ejecuta nada hasta que apruebes el plan.");
        vec![call(
            Req::OrchesterPlan,
            "orchester.plan",
            json!({ "project_root": self.root(), "message": task }),
        )]
    }

    /// Teclas del `/orchester` en curso: Esc lo descarta; Enter (con el cuadro vacío) lanza el
    /// plan aprobado. `None` si la tecla no es de este flujo.
    fn orchester_key(&mut self, key: KeyEvent) -> Option<Vec<Call>> {
        let flow = self.orchester.clone()?;
        match key.code {
            KeyCode::Esc => {
                self.orchester = None;
                self.info("Orchester descartado: no se lanzó nada.");
                Some(Vec::new())
            }
            KeyCode::Enter if self.chat_input.trim().is_empty() => match flow {
                crate::orchester::Flow::Review { agent, status } => {
                    self.info("Lanzando el lote…");
                    Some(vec![call(
                        Req::OrchesterLaunch,
                        "orchester.launch",
                        json!({
                            "agent": agent,
                            "project_root": self.root(),
                            "delegations": status["delegations"],
                        }),
                    )])
                }
                crate::orchester::Flow::Planning { .. } => {
                    self.info("El planeador todavía está escribiendo el plan.");
                    Some(Vec::new())
                }
            },
            _ => None,
        }
    }

    fn new_agent(&mut self) -> Vec<Call> {
        self.screen = Screen::NewAgent;
        Vec::new()
    }

    /// Comandos `/…` del chat (`CHAT_COMMANDS` y sus alias en inglés): `spawn [modelo] <tarea>`,
    /// `agente <nombre>`, `proveedores`, `recovery`, `salir`…
    fn run_command(&mut self, line: &str) -> Vec<Call> {
        let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        match cmd {
            "spawn" if !rest.is_empty() => {
                let (model, task) = match rest.split_once(' ') {
                    Some((m, t)) if looks_like_model(m) && !t.trim().is_empty() => {
                        (Some(m), t.trim())
                    }
                    _ => (None, rest),
                };
                self.new_agent.task = task.to_string();
                self.new_agent.exec = if model.is_some() {
                    Exec::Exact
                } else {
                    Exec::Later
                };
                self.new_agent.model = model.map(str::to_string);
                self.create()
            }
            "modelo" | "model" => {
                let draft = self.draft.take().unwrap_or_default();
                if self.available_models().iter().any(|m| m == rest) {
                    self.chat_model = Some(rest.to_string());
                    self.set_input(draft);
                } else {
                    self.error(format!("No hay un modelo disponible «{rest}»."));
                }
                Vec::new()
            }
            "ver" => self.open_preview(rest),
            "adjuntar" => {
                match self.find_file(rest) {
                    Some(p) => self.attach(p.display().to_string()),
                    None => self.error(format!("No encontré «{rest}».")),
                }
                Vec::new()
            }
            "ayuda" | "help" => {
                self.help_from = Some(self.screen);
                self.screen = Screen::Help;
                Vec::new()
            }
            "explain-route" | "explain" => self.open_explain(),
            "agent" | "agente" | "a" => {
                let n = rest.trim_start_matches('#');
                match self
                    .agents
                    .iter()
                    .find(|a| a["name"] == n || n.parse().ok() == a["number"].as_i64())
                {
                    Some(a) => {
                        let id = a["agent_id"].as_str().unwrap_or_default().to_string();
                        self.open_agent(id)
                    }
                    None => {
                        self.error(format!("No hay un agente «{n}»."));
                        Vec::new()
                    }
                }
            }
            "new" | "nuevo" | "spawn" => self.new_agent(),
            "providers" | "proveedores" => {
                let mut calls = self.go(Screen::Providers);
                // Lo guardado se ve ya; la cuota real llega sola en la siguiente lectura.
                calls.push(call(
                    Req::Providers,
                    "providers.list",
                    json!({ "refresh": true }),
                ));
                calls
            }
            "recovery" => self.go(Screen::Recovery),
            "context" | "contexto" | "ctx" => self.open_context(),
            "skills" => self.go(Screen::SharedSkills),
            "mcp" => self.go(Screen::SharedMcp),
            "stats" | "usage" => self.go(Screen::Stats),
            "avance" | "plan" => self.go(Screen::Plan),
            "branches" | "ramas" => self.go(Screen::Branches),
            "global" | "status" => self.go(Screen::GlobalStatus),
            "tasks" | "tareas" | "task" => self.go(Screen::Tasks),
            "milestones" | "milestone" => self.go(Screen::Milestones),
            "system" | "sistema" | "sys" => self.go(Screen::System),
            "profile" | "perfil" | "performance" => self.open_perf(),
            "quit" | "salir" | "q" => {
                self.quit = true;
                Vec::new()
            }
            "" => Vec::new(),
            other => {
                self.error(format!(
                    "Comando desconocido `{other}`. Usa: spawn [modelo] <tarea> · agente <nombre> · nuevo · proveedores · recovery · tasks · milestones · avance · branches · global · system · profile · context · skills · mcp · stats · quit"
                ));
                Vec::new()
            }
        }
    }

    fn create(&mut self) -> Vec<Call> {
        let f = &self.new_agent;
        if f.task.trim().is_empty() {
            self.error("Escribe la tarea del agente.");
            return Vec::new();
        }
        if f.exec == Exec::Exact && f.model.is_none() {
            self.error("Elige un modelo (Enter en «Ejecución») o cambia a «Decidir después».");
            return Vec::new();
        }
        if f.exec == Exec::Profile && f.profile.is_none() {
            self.error("Elige un profile (Enter en «Ejecución») o cambia a «Decidir después».");
            return Vec::new();
        }
        let params = json!({
            "title": f.task.trim(),
            "project_root": self.root(),
            "model": if f.exec == Exec::Exact { f.model.clone() } else { None },
            "profile": if f.exec == Exec::Profile { f.profile.clone() } else { None },
            "failover": FAILOVER[f.failover].0,
            "priority": PRIORITY[f.priority].0,
        });
        self.info("Creando agente…");
        vec![call(Req::Create, "agent.create", params)]
    }

    fn new_agent_key(&mut self, key: KeyEvent) -> Vec<Call> {
        let f = &mut self.new_agent;
        match key.code {
            KeyCode::Esc => return self.go(Screen::Chat),
            KeyCode::Up | KeyCode::BackTab => f.field = cycle(f.field, 5, false),
            KeyCode::Down | KeyCode::Tab => f.field = cycle(f.field, 5, true),
            KeyCode::Left | KeyCode::Right => {
                let fwd = key.code == KeyCode::Right;
                match f.field {
                    1 => f.exec = f.exec.cycle(fwd),
                    2 => f.failover = cycle(f.failover, FAILOVER.len(), fwd),
                    3 => f.priority = cycle(f.priority, PRIORITY.len(), fwd),
                    _ => {}
                }
            }
            KeyCode::Backspace if f.field == 0 => {
                f.task.pop();
            }
            KeyCode::Char(c) if f.field == 0 => f.task.push(c),
            KeyCode::Enter if f.field == 1 && f.exec != Exec::Later => {
                self.pick_for = PickFor::NewAgent;
                return self.go(Screen::ModelPicker);
            }
            KeyCode::Enter if f.field < 4 => f.field += 1,
            KeyCode::Enter => return self.create(),
            _ => {}
        }
        Vec::new()
    }

    /// 14 Explain Route: solo lectura; Esc vuelve al agente.
    fn explain_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.screen = Screen::Agent;
                self.refresh()
            }
            _ => Vec::new(),
        }
    }

    /// `/explain-route`: abre la explicación de la decisión de routing del agente abierto.
    fn open_explain(&mut self) -> Vec<Call> {
        if self.agent.is_none() {
            self.error("Abre un agente para ver por qué se eligió su modelo.");
            return Vec::new();
        }
        self.explain = None;
        self.screen = Screen::ExplainRoute;
        self.refresh()
    }

    fn picker_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if self.move_selection(key.code) {
            return Vec::new();
        }
        let back = match self.pick_for {
            PickFor::NewAgent => Screen::NewAgent,
            PickFor::Switch => Screen::Agent,
        };
        match key.code {
            KeyCode::Esc => {
                self.screen = back;
                if back == Screen::Agent {
                    return self.refresh();
                }
                Vec::new()
            }
            KeyCode::Enter if self.selected < self.profiles.len() => {
                // FLOW §8.3: un profile → Symphony elige entre los modelos utilizables.
                let profile = self.profiles[self.selected]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                match self.pick_for {
                    PickFor::NewAgent => {
                        self.new_agent.exec = Exec::Profile;
                        self.new_agent.profile = Some(profile);
                        self.new_agent.field = 2;
                        self.screen = Screen::NewAgent;
                        Vec::new()
                    }
                    PickFor::Switch => {
                        self.screen = Screen::Agent;
                        self.info(format!("Eligiendo el modelo para {profile}…"));
                        self.agent_call(Req::Switch, "agent.switch")
                            .map(|mut c| {
                                c.params["profile"] = json!(profile);
                                c
                            })
                            .into_iter()
                            .collect()
                    }
                }
            }
            KeyCode::Enter => {
                let Some(m) = self
                    .models
                    .get(self.selected - self.profiles.len())
                    .cloned()
                else {
                    return Vec::new();
                };
                let id = m["id"].as_str().unwrap_or_default().to_string();
                // FLOW §8.2: un modelo exacto no disponible nunca se sustituye en silencio.
                if !m["available"].as_bool().unwrap_or(false) {
                    self.error(format!(
                        "{id} no está disponible ({}). Elige otro, espera o Esc para cancelar.",
                        m["setup_state"].as_str().unwrap_or("?")
                    ));
                    return Vec::new();
                }
                match self.pick_for {
                    PickFor::NewAgent => {
                        self.new_agent.exec = Exec::Exact;
                        self.new_agent.model = Some(id);
                        self.new_agent.field = 2;
                        self.screen = Screen::NewAgent;
                        Vec::new()
                    }
                    PickFor::Switch => {
                        self.screen = Screen::Agent;
                        self.info(format!("Cambiando executor a {id}…"));
                        self.agent_call(Req::Switch, "agent.switch")
                            .map(|mut c| {
                                c.params["model"] = json!(id);
                                c
                            })
                            .into_iter()
                            .collect()
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    fn agent_key(&mut self, key: KeyEvent) -> Vec<Call> {
        let Some(a) = &mut self.agent else {
            return self.go(Screen::Chat);
        };
        if a.typing {
            match key.code {
                KeyCode::Esc => {
                    a.typing = false;
                    a.input.clear();
                }
                KeyCode::Backspace => {
                    a.input.pop();
                }
                KeyCode::Char(c) => a.input.push(c),
                KeyCode::Enter if !a.input.trim().is_empty() => {
                    let text = std::mem::take(&mut a.input);
                    a.typing = false;
                    return vec![call(
                        Req::Send,
                        "agent.send",
                        json!({ "agent": a.id, "text": text.trim() }),
                    )];
                }
                _ => {}
            }
            return Vec::new();
        }
        let confirm = std::mem::replace(&mut a.confirm_stop, false);
        // Decisión de compactación pendiente (P18.S3): dos únicas salidas, compactar
        // (opción por defecto) o permitir la sesión larga confirmada.
        if a.awaits_compact() {
            let id = a.id.clone();
            return match key.code {
                KeyCode::Enter => {
                    vec![call(
                        Req::Control,
                        "agent.next_phase",
                        json!({ "agent": id }),
                    )]
                }
                KeyCode::Char('L') => {
                    vec![call(
                        Req::Control,
                        "agent.long_session",
                        json!({ "agent": id }),
                    )]
                }
                _ => Vec::new(),
            };
        }
        let switch_tab = |a: &mut AgentView, tab: Tab| {
            a.tab = tab;
            a.scroll = 0;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.agent = None;
                return self.go(Screen::Chat);
            }
            KeyCode::Right | KeyCode::Tab => {
                let next = Tab::ALL[cycle(a.tab.index(), Tab::ALL.len(), true)];
                switch_tab(a, next);
            }
            KeyCode::Left | KeyCode::BackTab => {
                let next = Tab::ALL[cycle(a.tab.index(), Tab::ALL.len(), false)];
                switch_tab(a, next);
            }
            KeyCode::Char(c @ '1'..='6') => {
                let i = usize::from(c as u8 - b'1');
                switch_tab(a, Tab::ALL[i]);
            }
            KeyCode::Char('d') => switch_tab(a, Tab::Changes),
            KeyCode::Up | KeyCode::Char('k') => {
                scroll_view(a, -1);
                return Vec::new();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                scroll_view(a, 1);
                return Vec::new();
            }
            KeyCode::PageUp => {
                scroll_view(a, -10);
                return Vec::new();
            }
            KeyCode::PageDown => {
                scroll_view(a, 10);
                return Vec::new();
            }
            KeyCode::Char(c @ ('S' | 'K' | 'N')) => {
                let action = match c {
                    'S' => "switch",
                    'K' => "keep",
                    _ => "mute",
                };
                let call = a.resolve_suggestion(action);
                if call.is_none() {
                    self.info("No hay una sugerencia de modelo pendiente.");
                }
                return call.into_iter().collect();
            }
            KeyCode::Char('?') => return self.open_explain(),
            KeyCode::Char('v') => return self.open_flow(Screen::Validation),
            KeyCode::Char('g') => return self.open_flow(Screen::MergePreflight),
            KeyCode::Char('c') => return self.open_context(),
            KeyCode::Char('e') => {
                return vec![call(Req::Export, "agent.export", json!({ "agent": a.id }))];
            }
            KeyCode::Char('m') => {
                a.typing = true;
                switch_tab(a, Tab::Conversation);
            }
            KeyCode::Char('p') => {
                let method = if a.state() == "PAUSED" {
                    "agent.resume"
                } else {
                    "agent.pause"
                };
                return vec![call(Req::Control, method, json!({ "agent": a.id }))];
            }
            KeyCode::Char('s') => {
                self.pick_for = PickFor::Switch;
                return self.go(Screen::ModelPicker);
            }
            KeyCode::Char('o') => {
                let params = json!({ "agent": a.id });
                self.info("Abriendo la sesión en el CLI oficial…");
                return vec![call(Req::Attach, "agent.attach", params)];
            }
            KeyCode::Char('x') if confirm => {
                return vec![call(Req::Control, "agent.stop", json!({ "agent": a.id }))];
            }
            KeyCode::Char('x') => {
                a.confirm_stop = true;
                self.info("Pulsa x otra vez para detener el agente (el workspace se conserva).");
                return Vec::new();
            }
            _ => return Vec::new(),
        }
        self.tab_call().into_iter().collect()
    }

    /// El agente del que se muestra el contexto: el abierto o, si no hay, el chat.
    fn context_agent(&self) -> Option<String> {
        self.agent
            .as_ref()
            .or(self.chat.as_ref())
            .map(|a| a.id.clone())
    }

    /// Las partes del último handoff, con la dirección que se abre en la vista 21.
    pub fn overview_items(&self) -> Vec<Value> {
        self.ctx_overview
            .as_ref()
            .and_then(|o| o["items"].as_array().cloned())
            .unwrap_or_default()
    }

    /// `/context`: qué entró al último handoff del agente abierto (o del chat).
    fn open_context(&mut self) -> Vec<Call> {
        if self.context_agent().is_none() {
            self.error("Abre un agente o inicia el chat para ver su contexto.");
            return Vec::new();
        }
        self.ctx_overview = None;
        self.go(Screen::ContextOverview)
    }

    /// 20 Context Overview: Enter abre el original de la parte elegida.
    fn overview_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if self.move_selection(key.code) {
            return Vec::new();
        }
        match key.code {
            KeyCode::Enter => {
                let uri = self
                    .overview_items()
                    .get(self.selected)
                    .and_then(|i| i["path"].as_str().map(str::to_string))
                    .map(|p| {
                        if p.starts_with("ctx://") {
                            p
                        } else {
                            ctx_file_uri(&p)
                        }
                    });
                match uri {
                    Some(u) => {
                        self.ctx_uri = Some(u);
                        self.ctx_object = None;
                        self.ctx_scroll = 0;
                        self.go(Screen::ContextObject)
                    }
                    None => {
                        self.info("Esa parte no tiene un objeto de contexto que abrir.");
                        Vec::new()
                    }
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                if self.agent.is_some() {
                    self.screen = Screen::Agent;
                    self.refresh()
                } else {
                    self.go(Screen::Chat)
                }
            }
            _ => Vec::new(),
        }
    }

    /// 21 Context Object: solo lectura; ↑↓ baja y sube; Esc vuelve al resumen.
    fn object_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.ctx_scroll = self.ctx_scroll.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.ctx_scroll = self.ctx_scroll.saturating_add(1);
                Vec::new()
            }
            KeyCode::PageUp => {
                self.ctx_scroll = self.ctx_scroll.saturating_sub(10);
                Vec::new()
            }
            KeyCode::PageDown => {
                self.ctx_scroll = self.ctx_scroll.saturating_add(10);
                Vec::new()
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.screen = Screen::ContextOverview;
                self.selected = 0;
                self.refresh()
            }
            _ => Vec::new(),
        }
    }

    /// 32 y 33: ↑↓ elige; Espacio o Enter enciende/apaga; r relee; Esc vuelve.
    fn shared_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if self.move_selection(key.code) {
            return Vec::new();
        }
        let skills = self.screen == Screen::SharedSkills;
        match key.code {
            KeyCode::Char(' ') | KeyCode::Enter => {
                let list = if skills {
                    &self.shared_skills
                } else {
                    &self.shared_mcp
                };
                let Some(item) = list.get(self.selected) else {
                    return Vec::new();
                };
                let enabled = item["enabled"].as_bool() != Some(true);
                vec![call(
                    Req::SharedToggle,
                    if skills {
                        "skills.set_enabled"
                    } else {
                        "mcp.set_enabled"
                    },
                    json!({
                        "project_root": self.root(),
                        "name": item["name"],
                        "enabled": enabled,
                    }),
                )]
            }
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }

    /// Abre validación (28) o integración (26) del agente que se está mirando.
    fn open_flow(&mut self, screen: Screen) -> Vec<Call> {
        let Some(id) = self.agent.as_ref().map(|a| a.id.clone()) else {
            return Vec::new();
        };
        self.flow_agent = Some(id);
        self.validation = None;
        self.merge = None;
        self.go(screen)
    }

    /// 19: abre el selector con el perfil vigente resaltado.
    fn open_perf(&mut self) -> Vec<Call> {
        let current = self
            .system
            .as_ref()
            .and_then(|s| s["profile"].as_str())
            .unwrap_or("BALANCED");
        let idx = PERFORMANCE
            .iter()
            .position(|(id, _)| *id == current)
            .unwrap_or(1);
        let calls = self.go(Screen::PerformanceProfile);
        self.perf_sel = idx;
        calls
    }

    /// 15: lista de tareas.
    fn tasks_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if self.move_selection(key.code) {
            return Vec::new();
        }
        let item = self.tasks.get(self.selected).cloned();
        match key.code {
            KeyCode::Enter => {
                let Some(t) = item else { return Vec::new() };
                self.detail_task = Some(t);
                self.task_deps = None;
                self.screen = Screen::TaskDetail;
                self.refresh()
            }
            KeyCode::Char('a') => match item.as_ref().and_then(|t| t["agent_id"].as_str()) {
                Some(id) => self.open_agent(id.to_string()),
                None => Vec::new(),
            },
            KeyCode::Char('m') => self.go(Screen::Milestones),
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }

    /// 16: detalle de una tarea.
    fn task_detail_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Char('a') => {
                match self
                    .detail_task
                    .as_ref()
                    .and_then(|t| t["agent_id"].as_str())
                    .map(str::to_string)
                {
                    Some(id) => self.open_agent(id),
                    None => Vec::new(),
                }
            }
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('q') => {
                self.screen = Screen::Tasks;
                self.refresh()
            }
            _ => Vec::new(),
        }
    }

    /// 17: gate de un milestone.
    fn milestones_key(&mut self, key: KeyEvent) -> Vec<Call> {
        // Escribiendo el nombre de un milestone nuevo.
        if let Some((name, approval)) = self.milestone_input.as_mut() {
            match key.code {
                KeyCode::Esc => self.milestone_input = None,
                KeyCode::Tab => *approval = !*approval,
                KeyCode::Backspace => {
                    name.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    name.push(c);
                }
                KeyCode::Enter => {
                    let (n, a) = (name.trim().to_string(), *approval);
                    if n.is_empty() {
                        self.error("El milestone necesita un nombre.");
                        return Vec::new();
                    }
                    self.milestone_input = None;
                    return vec![call(
                        Req::MilestoneCreate,
                        "milestone.create",
                        json!({ "project_root": self.root(), "name": n, "requires_approval": a }),
                    )];
                }
                _ => {}
            }
            return Vec::new();
        }
        if key.code == KeyCode::Char('n') {
            self.milestone_input = Some((String::new(), true));
            return Vec::new();
        }
        if self.move_selection(key.code) {
            return Vec::new();
        }
        let item = self.milestones.get(self.selected).cloned();
        let decide = |decision: &str| -> Vec<Call> {
            item.as_ref()
                .map(|m| {
                    call(
                        Req::MilestoneDecide,
                        "milestone.decide",
                        json!({ "milestone": m["id"], "decision": decision }),
                    )
                })
                .into_iter()
                .collect()
        };
        match key.code {
            KeyCode::Char('a') => decide("approve"),
            KeyCode::Char('c') => decide("request_changes"),
            KeyCode::Char('h') => decide("hold"),
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }

    /// 36 (P17.S6): avance del plan. Enter abre el agente elegido.
    fn plan_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if self.move_selection(key.code) {
            return Vec::new();
        }
        match key.code {
            KeyCode::Enter | KeyCode::Char('a') => {
                match self
                    .agents
                    .get(self.selected)
                    .and_then(|a| a["agent_id"].as_str().map(str::to_string))
                {
                    Some(id) => self.open_agent(id),
                    None => Vec::new(),
                }
            }
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }

    /// 37 (P17.S6): ramas de git. Enter cambia sin confirmar; `d` borra siempre con
    /// confirmación y solo fuerza (con una segunda confirmación) si git avisa de que
    /// la rama no está integrada.
    fn branches_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if self.move_selection(key.code) {
            return Vec::new();
        }
        let pending = self.branch_pending.take();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            KeyCode::Enter => {
                let Some((name, current)) = self.branches.get(self.selected).map(|b| {
                    (
                        b["name"].as_str().map(str::to_string),
                        b["current"].as_bool().unwrap_or(false),
                    )
                }) else {
                    return Vec::new();
                };
                let Some(name) = name else {
                    return Vec::new();
                };
                if current {
                    self.info(format!("Ya estás en `{name}`."));
                    return Vec::new();
                }
                self.info(format!("Cambiando a `{name}`…"));
                vec![call(
                    Req::GitCheckout,
                    "git.checkout",
                    json!({ "branch": name }),
                )]
            }
            KeyCode::Char('d') => {
                let (name, current) = match self.branches.get(self.selected) {
                    Some(b) => (
                        b["name"].as_str().map(str::to_string),
                        b["current"].as_bool().unwrap_or(false),
                    ),
                    None => (None, false),
                };
                match delete_key(pending.as_ref(), name.as_deref(), current) {
                    DeleteAction::Ask(p) => {
                        self.branch_pending = Some(p.clone());
                        self.info(crate::branches::confirm_notice(&p.branch));
                        Vec::new()
                    }
                    DeleteAction::Delete { branch, force } => vec![call(
                        Req::GitDelete,
                        "git.delete_branch",
                        json!({ "branch": branch, "force": force }),
                    )],
                    DeleteAction::Cancel => {
                        if current {
                            self.error("No se puede borrar la rama en uso: cambia a otra antes.");
                        }
                        Vec::new()
                    }
                }
            }
            KeyCode::Char('r') => self.refresh(),
            _ => Vec::new(),
        }
    }

    /// 38 (P17.S6): status global entre proyectos; solo lectura (ADR-0022).
    fn global_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }

    /// 18: recursos y colas.
    fn system_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Char('p') => self.open_perf(),
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }

    /// 19: elegir el perfil de rendimiento.
    fn perf_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Up | KeyCode::Left | KeyCode::Char('k') | KeyCode::Char('h') => {
                self.perf_sel = cycle(self.perf_sel, PERFORMANCE.len(), false);
                Vec::new()
            }
            KeyCode::Down | KeyCode::Right | KeyCode::Char('j') | KeyCode::Char('l') => {
                self.perf_sel = cycle(self.perf_sel, PERFORMANCE.len(), true);
                Vec::new()
            }
            KeyCode::Enter => vec![call(
                Req::PerformanceSet,
                "performance.set",
                json!({ "profile": PERFORMANCE[self.perf_sel].0 }),
            )],
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::System),
            _ => Vec::new(),
        }
    }

    /// 28: validación del agente.
    /// El fallo de la última validación de cada tier, como mensaje para el agente.
    fn validation_failure_text(&self) -> Option<String> {
        let runs = self.validation.as_ref()?["runs"].as_array()?;
        let mut seen: Vec<i64> = Vec::new();
        let mut out: Vec<String> = Vec::new();
        for r in runs {
            let tier = r["tier"].as_i64().unwrap_or(0);
            if seen.contains(&tier) {
                continue;
            }
            seen.push(tier);
            for c in r["checks"].as_array().into_iter().flatten() {
                let status = c["status"].as_str().unwrap_or("");
                if status == "PASS" {
                    continue;
                }
                let name = c["name"].as_str().unwrap_or("?");
                let summary: Vec<&str> = c["summary"]
                    .as_str()
                    .unwrap_or("")
                    .lines()
                    .take(12)
                    .collect();
                out.push(format!(
                    "- tier {tier} · {name}: {status}\n{}",
                    summary.join("\n")
                ));
            }
        }
        (!out.is_empty()).then(|| {
            format!(
                "La validación de la tarea falló. Corrígelo y avisa cuando esté listo:\n{}",
                out.join("\n")
            )
        })
    }

    fn validation_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            // «Enviar al agente» (FLOW §15.1): el fallo vuelve a su sesión.
            KeyCode::Char('e') => match (&self.flow_agent, self.validation_failure_text()) {
                (Some(id), Some(text)) => vec![call(
                    Req::Send,
                    "agent.send",
                    json!({ "agent": id, "text": text }),
                )],
                (_, None) => {
                    self.info("No hay fallos de validación que enviar.");
                    Vec::new()
                }
                (None, _) => Vec::new(),
            },
            KeyCode::Char('r') => match &self.flow_agent {
                Some(id) => vec![call(
                    Req::ValidationRun,
                    "validation.run",
                    json!({ "agent": id, "tier": 2 }),
                )],
                None => Vec::new(),
            },
            KeyCode::Char('g') => {
                self.merge = None;
                self.go(Screen::MergePreflight)
            }
            KeyCode::Esc | KeyCode::Char('q') => self.back_to_agent(),
            _ => Vec::new(),
        }
    }

    fn back_to_agent(&mut self) -> Vec<Call> {
        if let Some(id) = self.flow_agent.clone() {
            self.agent = Some(AgentView::new(id));
        }
        self.go(Screen::Agent)
    }

    fn merge_id(&self) -> Option<String> {
        self.merge
            .as_ref()
            .and_then(|m| m["merge_request"]["id"].as_str())
            .map(str::to_string)
    }

    fn merge_call(&self, method: &'static str, extra: Value) -> Vec<Call> {
        let Some(id) = self.merge_id() else {
            return Vec::new();
        };
        let mut params = json!({ "merge_request": id });
        if let (Some(p), Some(e)) = (params.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        vec![call(Req::MergeAction, method, params)]
    }

    fn review_call(&self) -> Vec<Call> {
        match &self.flow_agent {
            Some(id) => vec![call(
                Req::ReviewStart,
                "review.start",
                json!({ "agent": id }),
            )],
            None => Vec::new(),
        }
    }

    fn has_conflicts(&self) -> bool {
        self.merge
            .as_ref()
            .and_then(|m| m["conflicts"].as_array())
            .is_some_and(|c| !c.is_empty())
    }

    /// 26: preflight de integración.
    fn merge_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Char('p') => match &self.flow_agent {
                Some(id) => vec![call(
                    Req::MergePrepare,
                    "merge.prepare",
                    json!({ "agent": id, "validate": true }),
                )],
                None => Vec::new(),
            },
            KeyCode::Char('a') => self.merge_call("merge.approve", json!({})),
            KeyCode::Char('i') => self.merge_call("merge.integrate", json!({})),
            KeyCode::Char('x') => self.merge_call("merge.abort", json!({})),
            KeyCode::Char('c') if self.has_conflicts() => self.go(Screen::ConflictReview),
            KeyCode::Char('w') => self.review_call(),
            KeyCode::Char('y') => self.go(Screen::ReviewResult),
            KeyCode::Char('v') => {
                self.validation = None;
                self.go(Screen::Validation)
            }
            KeyCode::Esc | KeyCode::Char('q') => self.back_to_agent(),
            _ => Vec::new(),
        }
    }

    /// 27: conflictos de la integración.
    fn conflict_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Char('m') => {
                self.merge_call("merge.resolve", json!({ "resolution": "manual" }))
            }
            KeyCode::Char('w') => self.review_call(),
            KeyCode::Char('x') => self.merge_call("merge.abort", json!({})),
            KeyCode::Char('p') => match &self.flow_agent {
                Some(id) => vec![call(
                    Req::MergePrepare,
                    "merge.prepare",
                    json!({ "agent": id, "validate": false }),
                )],
                None => Vec::new(),
            },
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::MergePreflight),
            _ => Vec::new(),
        }
    }

    /// 29: veredicto del review agent.
    fn review_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Char('w') => self.review_call(),
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::MergePreflight),
            _ => Vec::new(),
        }
    }

    /// 35: solo lectura.
    fn stats_key(&mut self, key: KeyEvent) -> Vec<Call> {
        match key.code {
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }

    fn recovery_key(&mut self, key: KeyEvent) -> Vec<Call> {
        if self.move_selection(key.code) {
            return Vec::new();
        }
        let item = self.recovery.get(self.selected).cloned();
        let act = |action: &str| -> Vec<Call> {
            item.as_ref()
                .map(|i| {
                    call(
                        Req::RecoveryAct,
                        "recovery.act",
                        json!({ "id": i["id"], "action": action }),
                    )
                })
                .into_iter()
                .collect()
        };
        match key.code {
            KeyCode::Char('r') => act("restart"),
            KeyCode::Char('c') => act("reclaim"),
            KeyCode::Char('s') => act("stop"),
            KeyCode::Char('x') => act("dismiss"),
            KeyCode::Enter => match item.as_ref().and_then(|i| i["agent_id"].as_str()) {
                Some(id) => self.open_agent(id.to_string()),
                None => Vec::new(),
            },
            KeyCode::Esc | KeyCode::Char('q') => self.go(Screen::Chat),
            _ => Vec::new(),
        }
    }
}

/// `proveedor/modelo` y no una ruta como `src/main.rs` (extensión alfabética).
fn looks_like_model(word: &str) -> bool {
    let Some((_, m)) = word.split_once('/') else {
        return false;
    };
    let ext_like = m
        .rsplit_once('.')
        .is_some_and(|(_, e)| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphabetic()));
    !m.is_empty() && !m.contains('/') && !ext_like
}

fn is_finished(a: &Value) -> bool {
    matches!(a["state"].as_str(), Some("COMPLETED" | "CANCELLED"))
}

/// Frase humana de cada estado (FLOW §7, regla UX 1).
pub fn state_phrase(state: &str) -> &'static str {
    match state {
        "CREATED" => "creándose",
        "READY" => "listo, sin executor asignado",
        "RUNNING" => "trabajando",
        "WAITING_PROVIDER" => "esperando un proveedor disponible",
        "WAITING_RESOURCE" => "esperando recursos de la máquina",
        "WAITING_DEPENDENCY" => "esperando otra tarea",
        "TESTING" => "corriendo validaciones",
        "BLOCKED" => "bloqueado: necesita tu decisión",
        "PAUSED" => "pausado",
        "COMPLETED" => "terminó su tarea",
        "FAILED" => "falló; su trabajo quedó guardado",
        "CANCELLED" => "detenido",
        _ => "estado desconocido",
    }
}

/// `14 s`, `3 min`, `2 h`: edad relativa (sin falsa precisión).
pub fn ago(now_ms: i64, at_ms: i64) -> String {
    let s = (now_ms - at_ms).max(0) / 1000;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        3600..86_400 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86_400),
    }
}
