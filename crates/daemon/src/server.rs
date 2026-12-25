//! Servidor IPC del daemon: una sola instancia por directorio de Symphony,
//! métodos `ping`, `status` y `shutdown`, timeout por request y apagado ordenado.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{Connection as SqliteConnection, OpenFlags};
use serde_json::{Value, json};
use symphony_adapter_common::AgentEvent;
use symphony_protocol::transport::{self, ListenerExt as _, LocalStream};
use symphony_protocol::{
    Connection, DailyTokens, Event, GitBranch, GitBranchRequest, GitBranchResult, GitBranches,
    GitDeleteBranchResult, GlobalProjectUsage, GlobalProviderUsage, GlobalUsage, Message,
    PROTOCOL_VERSION, Request, Response,
};
use symphony_store::{Writer, repo};

use crate::bus::{BusEvent, EventBus, EventSource};

/// Eventos que un suscriptor de la TUI puede atrasarse antes de perder los viejos.
const TUI_BUFFER: usize = 1024;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// Tiempo máximo para atender un request (STACK §47, §49).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Margen sobre la retención del scheduler en `hook.emit`: el `deny` tiene que salir antes
/// de que el cliente (`symphony hook emit`) venza, `client_secs` = `hold_secs` + 10 s
/// (`HoldTimes`, ADR-0003).
const HOOK_TIMEOUT_MARGIN: Duration = Duration::from_secs(5);
/// Tiempo que se espera a las conexiones abiertas al apagar.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Sin clientes ni agentes durante este tiempo, el daemon se apaga: hay uno por proyecto y antes
/// se quedaban todos en memoria. El siguiente `symphony` lo vuelve a arrancar.
const IDLE_EXIT: Duration = Duration::from_secs(10 * 60);
const IDLE_CHECK: Duration = Duration::from_secs(30);

/// Desde cuándo no hay nada que hacer.
#[derive(Default)]
struct Idle(Option<Instant>);

impl Idle {
    fn expired(&mut self, quiet: bool, now: Instant, limit: Duration) -> bool {
        if !quiet {
            self.0 = None;
            return false;
        }
        now.duration_since(*self.0.get_or_insert(now)) >= limit
    }
}

/// Plazo para atender un request. `hook.emit` puede retener una operación pesada hasta el
/// `hold_for` del proveedor: el plazo del IPC tiene que cubrir esa espera (auditoría
/// P13.S5). Si la cortara antes, se saltaría el cierre (registro de la herramienta, estado
/// del agente, respuesta `deny`) y el hook leería el corte como «sin veto».
fn request_deadline(state: &State, req: &Request) -> Duration {
    if matches!(req.method.as_str(), "hook.emit" | "op.begin") {
        let provider = req.params.get("provider").and_then(Value::as_str);
        return state.scheduling.hold_for(provider) + HOOK_TIMEOUT_MARGIN;
    }
    // Crear un agente corre `[worktree] prepare` (un `pnpm install` tarda minutos): cortarlo a
    // medias dejaba un worktree huérfano.
    if matches!(req.method.as_str(), "agent.create" | "agent.spawn") {
        return Duration::from_secs(30 * 60);
    }
    if req.method == "usage.live"
        || (matches!(req.method.as_str(), "providers.list" | "providers.refresh")
            && req
                .params
                .get("live")
                .and_then(Value::as_bool)
                .unwrap_or(false))
    {
        return Duration::from_secs(15);
    }
    REQUEST_TIMEOUT
}

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("ya hay un daemon de Symphony corriendo para {home}{}", pid.map(|p| format!(" (pid {p})")).unwrap_or_default())]
    AlreadyRunning { home: PathBuf, pid: Option<u32> },
    #[error("base de datos: {0}")]
    Store(#[from] symphony_store::StoreError),
    #[error("configuración inválida o ilegible: {0}")]
    Config(Box<symphony_core::ConfigError>),
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
}

fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> DaemonError {
    let context = context.into();
    move |source| DaemonError::Io { context, source }
}

/// Lock exclusivo sobre `<home>/run/symphonyd.lock`. Lo suelta el sistema
/// operativo cuando el proceso termina, aunque sea por un crash.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
    pid_path: PathBuf,
}

impl InstanceLock {
    pub fn acquire(home: &Path) -> Result<Self, DaemonError> {
        let dir = transport::run_dir(home);
        std::fs::create_dir_all(&dir).map_err(io(format!("no se pudo crear {}", dir.display())))?;
        let lock_path = transport::lock_path(home);
        let pid_path = dir.join("symphonyd.pid");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(io(format!("no se pudo abrir {}", lock_path.display())))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let pid = std::fs::read_to_string(&pid_path)
                    .ok()
                    .and_then(|s| s.trim().parse().ok());
                return Err(DaemonError::AlreadyRunning {
                    home: home.to_path_buf(),
                    pid,
                });
            }
            Err(TryLockError::Error(e)) => {
                return Err(io(format!("no se pudo bloquear {}", lock_path.display()))(
                    e,
                ));
            }
        }
        let mut pid_file = File::create(&pid_path)
            .map_err(io(format!("no se pudo escribir {}", pid_path.display())))?;
        writeln!(pid_file, "{}", std::process::id()).map_err(io("no se pudo escribir el pid"))?;
        Ok(Self {
            _file: file,
            pid_path,
        })
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.pid_path);
    }
}

struct State {
    started: Instant,
    home: PathBuf,
    shutdown: CancellationToken,
    /// Conexión de solo lectura (las escrituras van por el `Writer`).
    reader: Mutex<rusqlite::Connection>,
    bus: EventBus,
    writer: symphony_store::WriterHandle,
    runtime: crate::runtime::Runtime,
    /// Cola de operaciones pesadas (P08.S3).
    scheduling: Arc<crate::scheduling::Scheduling>,
    objects: symphony_object_store::ObjectStore,
}

use crate::runtime::now_ms;

/// Recuperación al arrancar (P03.S5): con el lock tomado, toda sesión `ACTIVE`
/// quedó de un daemon que murió. Se marca `INTERRUPTED` y va al Recovery Center.
async fn recover(writer: &Writer, home: &Path) -> Result<(), DaemonError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    writer
        .handle()
        .write(Box::new(move |t| {
            let recovered = repo::interrupt_orphan_sessions(t, now_ms())?;
            let released = repo::release_orphan_agents(t, now_ms())?;
            if released > 0 {
                tracing::warn!(
                    agentes = released,
                    "agentes cortados a media tarea; quedan listos para continuar"
                );
            }
            let _ = tx.send(recovered.len());
            Ok(())
        }))
        .await?;
    let recovered = rx.await.unwrap_or(0);
    let reader = Mutex::new(writer.reader()?);
    // Best effort: una fila que no se puede leer no impide arrancar (la validación de
    // checkpoints vuelve a correr en cada handoff).
    let agents = match reader.lock() {
        Ok(conn) => repo::list_agents_rows(&conn, None, false).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "no se pudieron listar los agentes para validar sus checkpoints");
            Vec::new()
        }),
        Err(_) => Vec::new(),
    };
    let objects = symphony_object_store::ObjectStore::new(
        symphony_core::SymphonyHome::at(home).objects_dir(),
    );
    // Checkpoints corruptos de agentes vivos (P13.S3): se marcan y van al Recovery Center.
    // Best effort: un error de lectura pasajero no impide arrancar; el handoff vuelve a validar.
    for agent in agents.into_iter().filter(|a| !a.state.is_terminal()) {
        if let Err(e) = crate::handoff::validated_checkpoint(
            &reader,
            &writer.handle(),
            &objects,
            agent.agent_id,
        )
        .await
        {
            tracing::warn!(agente = %agent.agent_id, error = %e, "no se pudo validar el checkpoint al arrancar");
        }
    }
    if recovered > 0 {
        tracing::warn!(
            sesiones = recovered,
            "sesiones interrumpidas por un cierre inesperado; ver Recovery Center"
        );
    }
    // Retención (P13.S4, DB §8): purga lo viejo al arrancar. Best effort: si la config
    // no se puede leer o el purge falla, el daemon arranca igual y se reintenta la próxima vez.
    match symphony_core::load_or_create(&symphony_core::SymphonyHome::user_for(home)) {
        Ok(config) => {
            if let Err(e) = purge_retention(writer, &config).await {
                tracing::warn!(error = %e, "retención: no se pudo purgar; se reintenta al próximo arranque");
            }
        }
        Err(e) => tracing::warn!(error = %e, "no se pudo leer la config; se salta la retención"),
    }
    Ok(())
}

/// Cada `write` del escritor es una transacción: `RETENTION_BATCH` filas como máximo por
/// ciclo, para no frenar al escritor con una purga grande.
const RETENTION_BATCH: i64 = 5000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Retención al arrancar (P13.S4, DB §8): purga en lotes eventos de agentes terminados
/// o archivados más viejos que `[retention].events_days` y muestras de recursos más
/// viejas que `[retention].samples_days`. Checkpoints y runs no se tocan. Sin hilos
/// nuevos: los lotes van por el writer único.
async fn purge_retention(
    writer: &Writer,
    config: &symphony_core::Config,
) -> Result<(), DaemonError> {
    let now = now_ms();
    let events_cutoff = now - i64::from(config.retention.events_days) * DAY_MS;
    let samples_cutoff = now - i64::from(config.retention.samples_days) * DAY_MS;
    let mut total_events = 0u64;
    let mut total_samples = 0u64;
    loop {
        let (tx, rx) = tokio::sync::oneshot::channel();
        writer
            .handle()
            .write(Box::new(move |t| {
                let events = repo::purge_old_events(t, events_cutoff, RETENTION_BATCH)?;
                let samples = repo::purge_old_resource_samples(t, samples_cutoff, RETENTION_BATCH)?;
                let _ = tx.send((events, samples));
                Ok(())
            }))
            .await?;
        let (events, samples) = rx.await.unwrap_or((0, 0));
        total_events += events as u64;
        total_samples += samples as u64;
        if events < RETENTION_BATCH as usize && samples < RETENTION_BATCH as usize {
            break;
        }
    }
    if total_events > 0 || total_samples > 0 {
        tracing::info!(
            eventos = total_events,
            muestras = total_samples,
            "retención: datos viejos purgados"
        );
    }
    Ok(())
}

/// El profile por defecto del tipo de este proyecto (`project.toml`); `None` si el home no es de
/// un proyecto o es de código.
fn project_kind_profile(home: &Path) -> Option<&'static str> {
    let root = home
        .parent()
        .filter(|_| home.file_name().is_some_and(|n| n == ".symphony"))?;
    let kind = symphony_core::load_project(root)
        .ok()
        .flatten()?
        .project
        .kind;
    (kind != symphony_core::ProjectKind::Code).then(|| kind.default_profile())
}

/// `[decision]` efectiva para este daemon: la del usuario con lo que `project.toml` sobreescriba
/// (ADR-0024, P19.S2). Fuera de un proyecto, la global tal cual.
fn decision_config_for(
    home: &Path,
    config: &symphony_core::Config,
) -> Result<symphony_core::DecisionConfig, DaemonError> {
    let root = home
        .parent()
        .filter(|_| home.file_name().is_some_and(|n| n == ".symphony"));
    match root {
        Some(root) => config
            .decision_for_project(root)
            .map_err(|e| DaemonError::Config(Box::new(e))),
        None => Ok(config.decision.clone()),
    }
}

/// `<proyecto>/.symphony/.gitignore`: el estado del daemon (base, worktrees, logs) no entra a git;
/// `project.toml` sí. Solo cuando el home es de un proyecto y no el del usuario (ADR-0018).
fn ignore_state_in_git(home: &Path) {
    if symphony_core::SymphonyHome::user_for(home).root() == home {
        return;
    }
    let path = home.join(".gitignore");
    if !path.exists() {
        // Sin esto el repo vería todo el estado como archivos nuevos. Si falla, solo se avisa.
        if let Err(e) = std::fs::write(
            &path,
            "*
!.gitignore
!project.toml
brain/
",
        ) {
            tracing::warn!(error = %e, "no se pudo escribir {}", path.display());
        }
    }
}

/// Corre el daemon hasta que se cancele `shutdown` (señal o request `shutdown`).
pub async fn serve(home: &Path, shutdown: CancellationToken) -> Result<(), DaemonError> {
    let _lock = InstanceLock::acquire(home)?;
    ignore_state_in_git(home);
    let db_path = symphony_core::SymphonyHome::at(home).db_path();
    let writer = Writer::start(&db_path)?;
    recover(&writer, home).await?;
    if let Err(e) = refresh_providers(&writer.handle()).await {
        tracing::warn!(error = %e, "no se pudo registrar a los proveedores");
    }
    // Lo aprendido se comparte entre proyectos a través del home del usuario (ADR-0018). Sin
    // un home de usuario distinto del del proyecto (tests de un solo directorio) no se comparte.
    let user = symphony_core::SymphonyHome::user_for(home);
    if user.root() != home {
        crate::learning::set_shared_db(Some(user.root().join("learning.db")));
        let (done, wait) = tokio::sync::oneshot::channel();
        writer
            .handle()
            .write(Box::new(move |t| {
                crate::learning::sync_from_shared(t);
                let _ = done.send(());
                Ok(())
            }))
            .await?;
        let _ = wait.await;
    }
    let reader = writer.reader()?;
    let runtime_reader = writer.reader()?;
    let listener = transport::listen(home).map_err(io("no se pudo abrir el socket IPC"))?;
    tracing::info!(pid = std::process::id(), home = %home.display(), "daemon listo");

    let bus = EventBus::new(
        writer.handle(),
        TUI_BUFFER,
        symphony_object_store::ObjectStore::new(
            symphony_core::SymphonyHome::at(home).objects_dir(),
        ),
    );
    let hook_cmd = std::env::current_exe().ok().map(|exe| {
        let sibling = exe
            .parent()
            .map(|d| d.join(format!("symphony{}", std::env::consts::EXE_SUFFIX)));
        let prog = sibling
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("symphony"));
        symphony_adapter_common::HookCommand {
            program: prog,
            args: vec!["hook".into(), "emit".into()],
        }
    });
    // La config se lee antes que el runtime: los permisos de los proveedores (`[providers.
    // permissions]`) se fijan al crear los adapters. Una config ilegible o inválida detiene
    // el arranque: caer a `ProviderPermissions::default()` dejaría a los CLIs con más acceso
    // del que el usuario eligió (auditoría P13.S5).
    let config = symphony_core::load_or_create(&symphony_core::SymphonyHome::user_for(home))
        .map_err(|e| DaemonError::Config(Box::new(e)))?;
    let permissions = config.providers.permissions.clone();
    let runtime = crate::runtime::Runtime::new(
        home,
        writer.handle(),
        runtime_reader,
        bus.clone(),
        crate::providers::builtin_arc(&permissions),
        hook_cmd,
    );
    // Backend de decisión (ADR-0024): `[decision]` del usuario con lo que el proyecto
    // sobreescriba. Sin backend (o si falla al construirlo) todo cae al router determinista.
    let decision_cfg = decision_config_for(home, &config)?;
    let decision_model =
        symphony_decision::HttpDecisionModel::from_config(&decision_cfg).map_err(|e| {
            DaemonError::Config(Box::new(symphony_core::ConfigError::Invalid {
                path: symphony_core::SymphonyHome::user_for(home)
                    .root()
                    .join("config.toml"),
                message: format!("[decision]: {e}"),
            }))
        })?;
    runtime.set_decision_model(
        decision_model
            .map(|m| Arc::new(m) as Arc<dyn symphony_decision::DecisionModel + Send + Sync>),
    );
    // ADR-0025: con `autostart` el daemon levanta el puente de Laya y lo detiene al apagarse.
    let _bridge = crate::bridge::start(&decision_cfg, user.root());
    runtime.watch_active_projects();
    let reclaim = runtime.clone();
    tokio::spawn(async move { reclaim.reclaim_disk(true).await });

    crate::dependencies::spawn(runtime.clone(), shutdown.clone());
    crate::suggestions::spawn(runtime.clone(), shutdown.clone());
    let scheduling = Arc::new(crate::scheduling::Scheduling::new(
        symphony_scheduler::Limits::default(),
    ));
    runtime.set_scheduling(scheduling.clone());
    scheduling.spawn(writer.handle(), shutdown.clone());

    {
        bus.set_health_config(crate::health::HealthConfig::from_config(&config));
        scheduling.set_limits(symphony_scheduler::Limits::from_config(&config.performance));
        scheduling.set_hold_cap(config.performance.hold_max_secs);
        let pressure = scheduling.clone();
        crate::resources::spawn(
            writer.handle(),
            home.to_path_buf(),
            config.performance.profile,
            crate::resources::SAMPLE_EVERY,
            shutdown.clone(),
            move |cpu, ram| pressure.set_pressure(cpu, ram),
        );
        // `routing.default_profile` puede ser un profile (`@code`) o un modelo exacto.
        if config.routing.default_profile.starts_with('@') {
            // Un proyecto de documentos o multimedia (ADR-0020) parte de su propio profile,
            // salvo que el usuario haya elegido otro por defecto.
            let by_kind =
                project_kind_profile(home).filter(|_| config.routing.default_profile == "@code");
            runtime.set_default_profile(by_kind.unwrap_or(&config.routing.default_profile));
        }
        runtime.set_chat_switch_tokens(config.chat.switch_at_tokens)
    }

    let state = Arc::new(State {
        started: Instant::now(),
        home: home.to_path_buf(),
        shutdown: shutdown.clone(),
        reader: Mutex::new(reader),
        bus,
        writer: writer.handle(),
        runtime,
        scheduling,
        objects: symphony_object_store::ObjectStore::new(
            symphony_core::SymphonyHome::at(home).objects_dir(),
        ),
    });
    let tracker = TaskTracker::new();
    let restored = state.runtime.clone();
    tokio::spawn(async move { restored.deliver_restored().await });

    let mut idle = Idle::default();
    let mut check = tokio::time::interval(IDLE_CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            _ = check.tick() => {
                let quiet = tracker.is_empty() && !state.runtime.has_pending_work();
                if idle.expired(quiet, Instant::now(), IDLE_EXIT) {
                    tracing::info!("sin clientes ni agentes: el daemon se apaga y vuelve a arrancar solo");
                    shutdown.cancel();
                }
            }
            accepted = listener.accept() => match accepted {
                Ok(stream) => { tracker.spawn(handle(stream, state.clone())); }
                Err(e) => tracing::warn!(error = %e, "fallo al aceptar una conexión"),
            },
        }
    }

    tracker.close();
    if tokio::time::timeout(DRAIN_TIMEOUT, tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!("había conexiones abiertas al apagar; se cierran");
    }
    state.bus.checkpoints_idle().await;
    drop(listener);
    transport::cleanup(home);
    writer.shutdown();
    tracing::info!("daemon detenido");
    Ok(())
}

async fn handle(stream: LocalStream, state: Arc<State>) {
    let mut conn = Connection::new(stream);
    loop {
        let msg = tokio::select! {
            () = state.shutdown.cancelled() => return,
            msg = conn.recv() => msg,
        };
        let reply = match msg {
            Ok(Some(Message::Request(req))) => {
                let id = req.id.clone();
                let deadline = request_deadline(&state, &req);
                match tokio::time::timeout(deadline, dispatch(req, &state)).await {
                    Ok(resp) => resp,
                    Err(_) => Response::error(id, "timeout", "el daemon no respondió a tiempo"),
                }
            }
            Ok(Some(Message::Subscribe(sub))) => {
                let process_agent = sub
                    .agent_id
                    .clone()
                    .filter(|_| sub.topics.iter().any(|t| t == TOPIC_AGENT_PROCESSES));
                if let Some(agent) = process_agent {
                    let exists = state.reader.lock().ok().is_some_and(|c| {
                        c.query_row("SELECT 1 FROM agents WHERE id = ?1", [&agent], |_| Ok(()))
                            .is_ok()
                    });
                    if !exists {
                        let _ = conn
                            .send(&Message::Response(Response::error(
                                sub.id,
                                "agent_not_found",
                                "el agente no existe",
                            )))
                            .await;
                        return;
                    }
                    let response = Response::ok(
                        sub.id,
                        json!({"topics":[TOPIC_AGENT_PROCESS_OUTPUT],"agent_id":agent}),
                    );
                    if conn.send(&Message::Response(response)).await.is_ok() {
                        stream_process_output(conn, &state, &agent).await;
                    }
                    return;
                }
                if sub.topics.iter().any(|t| t == TOPIC_AGENT_PROCESSES) {
                    let _ = conn
                        .send(&Message::Response(Response::error(
                            sub.id,
                            "invalid_params",
                            "agent.processes requiere agent_id",
                        )))
                        .await;
                    return;
                }
                if !sub
                    .topics
                    .iter()
                    .any(|t| t == TOPIC_AGENT_EVENT || t == "*")
                {
                    Response::error(
                        sub.id,
                        "unknown_topic",
                        format!("tópicos disponibles: `{TOPIC_AGENT_EVENT}`"),
                    )
                } else {
                    let ok = Response::ok(sub.id, json!({ "topics": [TOPIC_AGENT_EVENT] }));
                    if conn.send(&Message::Response(ok)).await.is_ok() {
                        stream_events(conn, &state).await;
                    }
                    return;
                }
            }
            Ok(Some(_)) => Response::error(
                "",
                "invalid_message",
                "el cliente solo puede enviar request o subscribe",
            ),
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(error = %e, "mensaje inválido; se cierra la conexión");
                let _ = conn
                    .send(&Message::Response(Response::error(
                        "",
                        "bad_request",
                        e.to_string(),
                    )))
                    .await;
                return;
            }
        };
        if conn.send(&Message::Response(reply)).await.is_err() {
            return;
        }
    }
}

async fn stream_process_output(mut conn: Connection<LocalStream>, state: &State, agent: &str) {
    use tokio::sync::broadcast::error::RecvError;
    let mut rx = state.bus.subscribe();
    loop {
        let event = tokio::select! {
            () = state.shutdown.cancelled() => return,
            _ = conn.recv() => return,
            ev = rx.recv() => ev,
        };
        let msg = match event {
            Ok(ev) if ev.agent_id.as_deref() == Some(agent) => match &ev.event {
                AgentEvent::ToolOutput {
                    tool_use_id,
                    tool,
                    text,
                } => Event::new(
                    TOPIC_AGENT_PROCESS_OUTPUT,
                    json!({"agent_id":agent,"run_id":ev.run_id,"tool_use_id":tool_use_id,"tool":tool,"text":symphony_core::redact(text).into_owned(),"occurred_at":ev.occurred_at}),
                ),
                _ => continue,
            },
            Ok(_) => continue,
            Err(RecvError::Lagged(missed)) => Event::new(TOPIC_LAGGED, json!({"missed":missed})),
            Err(RecvError::Closed) => return,
        };
        if conn.send(&Message::Event(msg)).await.is_err() {
            return;
        }
    }
}

/// Tópico de los eventos canónicos de agentes (IDEA §5.3).
pub const TOPIC_AGENT_EVENT: &str = "agent.event";
pub const TOPIC_AGENT_PROCESSES: &str = "agent.processes";
pub const TOPIC_AGENT_PROCESS_OUTPUT: &str = "agent.process.output";
/// El suscriptor se atrasó y perdió eventos: tiene que releer el estado.
pub const TOPIC_LAGGED: &str = "bus.lagged";

/// Conexión suscrita: reenvía el bus hasta que el cliente cierre o el daemon se apague.
/// Lo que llega ya está persistido (el bus guarda antes de difundir).
async fn stream_events(mut conn: Connection<LocalStream>, state: &State) {
    use tokio::sync::broadcast::error::RecvError;
    let mut rx = state.bus.subscribe();
    loop {
        let event = tokio::select! {
            () = state.shutdown.cancelled() => return,
            // Una suscripción no manda nada más: cualquier mensaje o EOF la cierra.
            _ = conn.recv() => return,
            ev = rx.recv() => ev,
        };
        let msg = match event {
            Ok(ev) => Event::new(
                TOPIC_AGENT_EVENT,
                json!({
                    "project_id": ev.project_id,
                    "agent_id": ev.agent_id,
                    "run_id": ev.run_id,
                    "type": ev.event.type_name(),
                    "source": ev.source.as_str(),
                    "occurred_at": ev.occurred_at,
                }),
            ),
            Err(RecvError::Lagged(missed)) => Event::new(TOPIC_LAGGED, json!({ "missed": missed })),
            Err(RecvError::Closed) => return,
        };
        if conn.send(&Message::Event(msg)).await.is_err() {
            return;
        }
    }
}

async fn dispatch(req: Request, state: &State) -> Response {
    if !(req.params.is_null() || req.params.is_object()) {
        return Response::error(req.id, "invalid_params", "`params` tiene que ser un objeto");
    }
    match req.method.as_str() {
        "ping" => Response::ok(req.id, json!({ "pong": true })),
        "status" => Response::ok(req.id, status(state)),
        "shutdown" => {
            tracing::info!("apagado pedido por un cliente");
            state.shutdown.cancel();
            Response::ok(req.id, json!({ "stopping": true }))
        }
        "hook.emit" => hook_emit(req, state).await,
        "op.begin" => op_begin(req, state).await,
        "op.end" => op_end(&req, state),
        "providers.list" => providers_list(req, state).await,
        "usage.get" => usage_get(req, state),
        "usage.live" => usage_live(req, state).await,
        "usage.global" => usage_global(req, state),
        "git.branches" => git_branches(req, state),
        "git.checkout" => git_checkout(req, state),
        "git.delete_branch" => git_delete_branch(req, state),
        "providers.refresh" => match refresh_providers(&state.writer).await {
            Ok(()) => providers_list(req, state).await,
            Err(e) => Response::error(req.id, "store_error", e.to_string()),
        },
        "agent.create" | "agent.spawn" => agent_create(req, state).await,
        "agent.list" | "agents.list" => agent_list(req, state),
        "chat.get" => chat_get(req, state),
        "chat.send" => chat_send(req, state).await,
        "skills.list" => skills_list(&req),
        "agent.inspect" => agent_inspect(req, state).await,
        "agent.send" => agent_send(req, state).await,
        "agent.pause" => agent_pause(req, state).await,
        "agent.resume" => agent_resume(req, state).await,
        "agent.stop" => agent_stop(req, state).await,
        "agent.interrupt" => agent_interrupt(req, state).await,
        "agent.kill" => agent_kill(req, state).await,
        "agent.switch" => agent_switch(req, state).await,
        "agent.next_phase" => agent_next_phase(req, state).await,
        "agent.long_session" => agent_long_session(req, state).await,
        "agent.diff" => agent_diff(req, state).await,
        "agent.logs" => agent_logs(req, state).await,
        "agent.export" => agent_export(req, state).await,
        "agent.attach" => agent_attach(req, state).await,
        "agent.activity" => agent_view(req, state, |c, a| {
            crate::views::activity(c, a, 200).map(|v| json!({ "items": v }))
        }),
        "agent.processes" => agent_view_with_objects(req, state),
        "agent.history" => agent_view(req, state, crate::views::history),
        "models.list" => read_view(req, state, |c| {
            crate::views::models(c, now_ms()).map(|v| json!({ "models": v }))
        }),
        "profiles.list" => read_view(req, state, |c| {
            let rows = crate::routing::list_profiles(c).map_err(rusqlite::Error::from)?;
            Ok(
                json!({ "profiles": rows.into_iter().map(|(id, description, weights)| json!({
                "id": id,
                "description": description,
                "weights": serde_json::from_str::<Value>(&weights).unwrap_or(Value::Null),
            })).collect::<Vec<_>>() }),
            )
        }),
        "route.explain" => agent_view(req, state, |c, agent| {
            let id = agent.parse().map_err(|_| rusqlite::Error::InvalidQuery)?;
            crate::routing::explain(c, id, 5)
                .map(|d| json!({ "agent_id": agent, "decisions": d }))
                .map_err(rusqlite::Error::from)
        }),
        "context.inspect" => agent_view(req, state, crate::context_views::inspect),
        "context.stats" => read_view(req, state, crate::context_views::stats),
        "context.raw" => context_raw(req, state),
        "context.search" | "context.retrieve" | "context.lines" => context_mcp(req, state).await,
        "skills.shared" | "mcp.list" => shared_list(req, state).await,
        "skills.set_enabled" | "mcp.set_enabled" => shared_toggle(req, state).await,
        "fact.set" => fact_set(req, state).await,
        "fact.list" => fact_list(req, state),
        "provider.set_enabled" => provider_set_enabled(req, state).await,
        "project.status" => project_status(req, state).await,
        "project.init" => project_init(req).await,
        // P17.S4: la TUI pregunta si puede animar (mascota del chat).
        "config.ui" => config_ui(req, state),
        "merge.prepare" => merge_prepare(req, state).await,
        "merge.approve" | "merge.abort" | "merge.integrate" | "merge.resolve" => {
            merge_action(req, state).await
        }
        "merge.get" => merge_get(req, state),
        "review.start" => review_start(req, state).await,
        "suggestion.list" => {
            let project = resolve_project(state, &req.params);
            match project {
                Ok(p) => match state.runtime.suggestion_list(p.id) {
                    Ok(v) => Response::ok(req.id, v),
                    Err(e) => Response::error(req.id, "suggestion_error", e),
                },
                Err(e) => Response::error(req.id, "invalid_params", e),
            }
        }
        "suggestion.resolve" => {
            let id = req.params.get("id").and_then(Value::as_str);
            let action = req.params.get("action").and_then(Value::as_str);
            match (id, action) {
                (Some(id), Some(action)) => {
                    let runtime = state.runtime.clone();
                    let (id, action) = (id.to_string(), action.to_string());
                    let done =
                        tokio::spawn(async move { runtime.suggestion_resolve(&id, &action).await })
                            .await;
                    match done {
                        Ok(Ok(v)) => Response::ok(req.id, v),
                        Ok(Err(e)) => Response::error(req.id, "suggestion_error", e),
                        Err(e) => Response::error(req.id, "suggestion_error", e.to_string()),
                    }
                }
                _ => Response::error(req.id, "invalid_params", "faltan `id` y `action`"),
            }
        }
        "plugin.list" => {
            let root = req
                .params
                .get("project_root")
                .and_then(Value::as_str)
                .map(str::to_string);
            Response::ok(req.id, state.runtime.plugin_list(root.as_deref()))
        }
        "plugin.check" => match req.params.get("name").and_then(Value::as_str) {
            Some(name) => match state.runtime.plugin_check(name).await {
                Ok(v) => Response::ok(req.id, v),
                Err(e) => Response::error(req.id, "plugin_not_found", e),
            },
            None => Response::error(req.id, "invalid_params", "falta `name`"),
        },
        "chat.merge.prepare" | "chat.merge.review" | "chat.merge.integrate" => {
            chat_merge(req, state).await
        }
        "batch.create" => batch_create(req, state).await,
        "orchester.plan" => orchester_plan(req, state).await,
        "orchester.status" => orchester_status(req, state).await,
        "orchester.launch" => orchester_launch(req, state).await,
        "batch.status" => batch_status(req, state),
        "batch.integrate" => batch_integrate(req, state).await,
        "validation.run" => validation_run(req, state).await,
        "validation.get" => validation_get(req, state),
        "task.list" => task_list(req, state),
        "system.get" => system_get(req, state),
        "performance.set" => performance_set(req, state).await,
        "task.depend" | "task.undepend" => task_depend(req, state).await,
        "task.deps" => task_deps(req, state),
        "task.resolve_dependency" => task_resolve(req, state).await,
        "milestone.create" => milestone_create(req, state).await,
        "milestone.list" => milestone_list(req, state),
        "milestone.assign" => milestone_assign(req, state).await,
        "milestone.decide" => milestone_decide(req, state).await,
        "recovery.list" => recovery_list(req, state),
        "recovery.act" => recovery_act(req, state).await,
        other => Response::error(
            req.id,
            "unknown_method",
            format!("método desconocido: `{other}`"),
        ),
    }
}

async fn agent_create(req: Request, state: &State) -> Response {
    let p = &req.params;
    let title = match p.get("title").and_then(Value::as_str) {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => return Response::error(req.id, "invalid_params", "falta `title` con la tarea"),
    };
    let project_root = match p.get("project_root").and_then(Value::as_str) {
        Some(r) => PathBuf::from(r),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let description = p
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_string);
    let execution = if let Some(model) = p.get("model").and_then(Value::as_str) {
        crate::runtime::Execution::Exact(model.to_string())
    } else if let Some(exact) = p.get("exact").and_then(Value::as_str) {
        crate::runtime::Execution::Exact(exact.to_string())
    } else if let Some(profile) = p.get("profile").and_then(Value::as_str) {
        crate::runtime::Execution::Profile(profile.to_string())
    } else {
        crate::runtime::Execution::DecideLater
    };
    let failover = match enum_param(p, "failover", symphony_core::FailoverPolicy::Any) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let context_mode = match enum_param(p, "context_mode", symphony_core::ContextMode::Balanced) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let priority = p.get("priority").and_then(Value::as_i64).unwrap_or(0);
    // `depends_on` se valida entero: un elemento inválido no se descarta en silencio, porque
    // eso quitaría una restricción de ejecución que el cliente pidió (auditoría P13.S5).
    let depends_on: Vec<String> = match p.get("depends_on") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut deps = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(s) if !s.trim().is_empty() => deps.push(s.to_string()),
                    _ => {
                        return Response::error(
                            req.id,
                            "invalid_params",
                            "`depends_on` solo admite referencias de texto no vacías",
                        );
                    }
                }
            }
            deps
        }
        Some(_) => {
            return Response::error(
                req.id,
                "invalid_params",
                "`depends_on` debe ser un array de referencias de texto",
            );
        }
    };

    let raw_attachments = match crate::attachments::parse_param(p) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let attachments = match crate::attachments::ingest(
        &raw_attachments,
        Some(&project_root),
        &state.writer,
        &state.objects,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_attachment", e),
    };

    let create_req = crate::runtime::CreateAgent {
        project_root,
        title,
        description,
        execution,
        failover,
        context_mode,
        priority,
        chat: p.get("chat").and_then(Value::as_bool).unwrap_or(false),
        depends_on,
        review: false,
        plan_only: false,
    };

    // En su propia tarea: si el request vence (REQUEST_TIMEOUT), la creación
    // termina igual (o hace su rollback) en vez de cortarse con el worktree a medias.
    let runtime = state.runtime.clone();
    let created = tokio::spawn(async move {
        runtime
            .create_agent_with_attachments(create_req, attachments)
            .await
    })
    .await;
    let created = match created {
        Ok(result) => result,
        Err(e) => return Response::error(req.id, "internal", e.to_string()),
    };
    match created {
        Ok(c) => Response::ok(
            req.id,
            json!({
                "agent_id": c.agent_id.to_string(),
                "task_id": c.task_id.to_string(),
                "number": c.number,
                "name": symphony_core::agent_name(c.number),
                "task_code": c.task_code,
                "worktree": c.worktree.display().to_string(),
                "branch": c.branch,
                "state": c.state.as_str(),
                "state_reason": c.state_reason,
                "run": c.run.map(|(r, m)| json!({ "run_id": r.to_string(), "model": m })),
            }),
        ),
        Err(e) => Response::error(req.id, e.code(), e.to_string()),
    }
}

/// El agente del chat del proyecto, si ya existe (P07.5.S7). No crea nada: abrir Symphony
/// no debe dejar worktrees; el chat nace con el primer mensaje (`agent.create` con `chat`).
fn chat_get(req: Request, state: &State) -> Response {
    // `project_root` ya es la raíz del repo (la devuelve `project.status`).
    let root = project_root_param(&req.params).display().to_string();
    read_view(req, state, |c| {
        let project = repo::project_by_root(c, &root).ok().flatten();
        let agent = project
            .as_ref()
            .and_then(|p| repo::chat_agent(c, p.id).ok().flatten());
        let graph_root = agent
            .as_ref()
            .and_then(|a| a.worktree_id)
            .and_then(|id| repo::get_worktree(c, id).ok())
            .map_or_else(|| PathBuf::from(&root), |w| PathBuf::from(w.path));
        state
            .runtime
            .ensure_graph(&graph_root, project.map(|p| p.id.to_string()));
        Ok(json!({ "agent_id": agent.map(|a| a.id.to_string()) }))
    })
}

/// Envía un mensaje (y adjuntos opcionales, ADR-0026 §1) al chat general del proyecto;
/// si todavía no existe el agente de chat, lo crea con ese primer mensaje.
async fn chat_send(req: Request, state: &State) -> Response {
    let p = &req.params;
    let text = match p
        .get("text")
        .or_else(|| p.get("message"))
        .and_then(Value::as_str)
    {
        Some(t) if !t.trim().is_empty() => t.to_string(),
        _ => return Response::error(req.id, "invalid_params", "falta `text` o `message`"),
    };
    let project_root = project_root_param(p);
    let raw_attachments = match crate::attachments::parse_param(p) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let attachments = match crate::attachments::ingest(
        &raw_attachments,
        Some(&project_root),
        &state.writer,
        &state.objects,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_attachment", e),
    };
    let existing = {
        let root_str = project_root.display().to_string();
        state.reader.lock().ok().and_then(|c| {
            repo::project_by_root(&c, &root_str)
                .ok()
                .flatten()
                .and_then(|pr| repo::chat_agent(&c, pr.id).ok().flatten())
                .map(|a| a.id)
        })
    };
    if let Some(agent_id) = existing {
        return match state.runtime.deliver(agent_id, &text, attachments).await {
            Ok(queued) => Response::ok(
                req.id,
                json!({ "ok": true, "queued": queued, "agent_id": agent_id.to_string() }),
            ),
            Err(e) => Response::error(req.id, "agent_error", e.0),
        };
    }
    let execution = if let Some(model) = p.get("model").and_then(Value::as_str) {
        crate::runtime::Execution::Exact(model.to_string())
    } else if let Some(exact) = p.get("exact").and_then(Value::as_str) {
        crate::runtime::Execution::Exact(exact.to_string())
    } else if let Some(profile) = p.get("profile").and_then(Value::as_str) {
        crate::runtime::Execution::Profile(profile.to_string())
    } else {
        crate::runtime::Execution::DecideLater
    };
    let create_req = crate::runtime::CreateAgent {
        project_root,
        title: text,
        description: None,
        execution,
        failover: symphony_core::FailoverPolicy::Any,
        context_mode: symphony_core::ContextMode::Balanced,
        priority: 0,
        chat: true,
        depends_on: Vec::new(),
        review: false,
        plan_only: false,
    };
    let runtime = state.runtime.clone();
    let created = tokio::spawn(async move {
        runtime
            .create_agent_with_attachments(create_req, attachments)
            .await
    })
    .await;
    match created {
        Ok(Ok(c)) => Response::ok(
            req.id,
            json!({
                "ok": true,
                "agent_id": c.agent_id.to_string(),
                "run_id": c.run.as_ref().map(|(r, _)| r.to_string()),
                "state": c.state.as_str(),
            }),
        ),
        Ok(Err(e)) => Response::error(req.id, e.code(), e.to_string()),
        Err(e) => Response::error(req.id, "internal", e.to_string()),
    }
}

/// Catálogo de skills y comandos de un proveedor (`anthropic` u `openai`) para el autocompletado
/// del chat. Lee del disco: no crea sesiones ni gasta cuota.
fn skills_list(req: &Request) -> Response {
    let provider = req
        .params
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("");
    let root = project_root_param(&req.params);
    let Some(home) = std::env::home_dir() else {
        return Response::error(
            req.id.clone(),
            "no_home",
            "no se encontró la carpeta del usuario",
        );
    };
    let skills: Vec<Value> = crate::skills::catalog(provider, &home, Some(&root))
        .iter()
        .map(crate::skills::Skill::to_json)
        .collect();
    Response::ok(req.id.clone(), json!({ "skills": skills }))
}

/// `(RAM en MB, tokens)` de cada agente. La RAM es la suma de los picos de sus procesos abiertos
/// (se muestrean cada 5 s): una cota por arriba, no la lectura del instante.
fn agent_load(
    c: &rusqlite::Connection,
) -> rusqlite::Result<std::collections::HashMap<String, (i64, i64)>> {
    let mut out = std::collections::HashMap::<String, (i64, i64)>::new();
    let mut each = |sql: &str, put: fn(&mut (i64, i64), i64)| -> rusqlite::Result<()> {
        let mut stmt = c.prepare(sql)?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (id, n) = row?;
            put(out.entry(id).or_default(), n);
        }
        Ok(())
    };
    each(
        "SELECT r.agent_id, COALESCE(SUM(p.peak_rss_bytes), 0) / 1048576
         FROM processes p JOIN agent_runs r ON r.id = p.run_id
         WHERE p.ended_at IS NULL AND r.ended_at IS NULL GROUP BY r.agent_id",
        |v, n| v.0 = n,
    )?;
    each(
        "SELECT r.agent_id, COALESCE(SUM(COALESCE(u.tokens_in, 0) + COALESCE(u.tokens_out, 0)), 0)
         FROM usage_records u JOIN agent_runs r ON r.id = u.run_id GROUP BY r.agent_id",
        |v, n| v.1 = n,
    )?;
    Ok(out)
}

fn agent_list(req: Request, state: &State) -> Response {
    let p = &req.params;
    let all = p.get("all").and_then(Value::as_bool).unwrap_or(false);
    let project_id = p
        .get("project_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<symphony_core::ProjectId>().ok())
        .or_else(|| {
            p.get("project_root").and_then(Value::as_str).and_then(|r| {
                state.reader.lock().ok().and_then(|conn| {
                    repo::project_by_root(&conn, r)
                        .ok()
                        .flatten()
                        .map(|pr| pr.id)
                })
            })
        });
    let load;
    let rows = match state.reader.lock() {
        Ok(conn) => {
            load = agent_load(&conn).unwrap_or_default();
            repo::list_agents_rows(&conn, project_id, all)
        }
        Err(_) => {
            return Response::error(req.id, "store_error", "lector de la base no disponible");
        }
    };
    match rows {
        Ok(agents) => {
            let list: Vec<Value> = agents
                .into_iter()
                .map(|a| {
                    let (ram_mb, tokens) = load
                        .get(&a.agent_id.to_string())
                        .copied()
                        .unwrap_or_default();
                    json!({
                        "agent_id": a.agent_id.to_string(),
                        "ram_mb": ram_mb,
                        "tokens": tokens,
                        "queued": state.runtime.queued_texts(a.agent_id).len(),
                        "number": a.number,
                        "name": symphony_core::agent_name(a.number),
                        "state": a.state.as_str(),
                        "state_reason": a.state_reason,
                        "task_code": a.task_code,
                        "task_title": a.task_title,
                        "provider_id": a.provider_id,
                        "model_id": a.model_id,
                        "branch": a.branch,
                    })
                })
                .collect();
            Response::ok(req.id, json!({ "agents": list }))
        }
        Err(e) => Response::error(req.id, "store_error", e.to_string()),
    }
}

fn resolve_agent_id(state: &State, p: &Value) -> Result<symphony_core::AgentId, String> {
    let ident = p
        .get("agent")
        .or_else(|| p.get("agent_id"))
        .or_else(|| p.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| "falta parámetro `agent` o `agent_id`".to_string())?;
    let project_id = p
        .get("project_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<symphony_core::ProjectId>().ok())
        .or_else(|| {
            p.get("project_root").and_then(Value::as_str).and_then(|r| {
                state.reader.lock().ok().and_then(|conn| {
                    repo::project_by_root(&conn, r)
                        .ok()
                        .flatten()
                        .map(|pr| pr.id)
                })
            })
        });
    state
        .runtime
        .find_agent(ident, project_id)
        .map(|a| a.id)
        .map_err(|e| e.0)
}

async fn agent_inspect(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.inspect(agent_id).await {
        Ok(v) => Response::ok(req.id, v),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_send(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    let text = match req
        .params
        .get("text")
        .or_else(|| req.params.get("message"))
        .and_then(Value::as_str)
    {
        Some(t) => t,
        None => return Response::error(req.id, "invalid_params", "falta `text` o `message`"),
    };
    let raw_attachments = match crate::attachments::parse_param(&req.params) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let base_dir = req
        .params
        .get("project_root")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok());
    let attachments = match crate::attachments::ingest(
        &raw_attachments,
        base_dir.as_deref(),
        &state.writer,
        &state.objects,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_attachment", e),
    };
    // Con el executor vivo el mensaje entra por stdin o queda en cola; si el turno ya terminó,
    // se retoma la sesión del CLI (P07.5.S1).
    match state.runtime.deliver(agent_id, text, attachments).await {
        Ok(queued) => Response::ok(req.id, json!({ "ok": true, "queued": queued })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_pause(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.pause(agent_id).await {
        Ok(()) => Response::ok(req.id, json!({ "ok": true, "state": "PAUSED" })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_resume(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.resume(agent_id).await {
        Ok(()) => Response::ok(req.id, json!({ "ok": true, "state": "RUNNING" })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_stop(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.stop(agent_id).await {
        Ok(()) => Response::ok(req.id, json!({ "ok": true, "state": "CANCELLED" })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_interrupt(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.interrupt(agent_id).await {
        Ok(()) => Response::ok(req.id, json!({ "ok": true, "state": "READY" })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_kill(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.kill(agent_id).await {
        Ok(()) => Response::ok(req.id, json!({ "ok": true, "state": "CANCELLED" })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_switch(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    let message = req.params.get("message").and_then(Value::as_str);
    // Por profile (FLOW §8.3): el router elige el modelo.
    if let Some(profile) = req.params.get("profile").and_then(Value::as_str) {
        return match state
            .runtime
            .switch_to_profile(agent_id, profile, message)
            .await
        {
            Ok((run_id, model)) => Response::ok(
                req.id,
                json!({ "ok": true, "run_id": run_id.to_string(), "model": model, "profile": profile }),
            ),
            Err(e) => Response::error(req.id, "agent_error", e.0),
        };
    }
    let model = match req.params.get("model").and_then(Value::as_str) {
        Some(m) => m,
        None => return Response::error(req.id, "invalid_params", "falta `model` o `profile`"),
    };
    match state
        .runtime
        .switch_with_message(agent_id, model, message)
        .await
    {
        Ok(run_id) => Response::ok(
            req.id,
            json!({ "ok": true, "run_id": run_id.to_string(), "model": model }),
        ),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

/// El usuario confirma la fase siguiente del plan (`[plan] phase_start = "ask"`).
async fn agent_next_phase(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.start_next_phase(agent_id).await {
        Ok(run_id) => Response::ok(req.id, json!({ "ok": true, "run_id": run_id.to_string() })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

/// El usuario permitió una sesión larga: la fase siguiente arranca sin compactar
/// (enmienda ADR-0013 D2, P18.S3).
async fn agent_long_session(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.allow_long_session(agent_id).await {
        Ok(run_id) => Response::ok(req.id, json!({ "ok": true, "run_id": run_id.to_string() })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_diff(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    match state.runtime.diff(agent_id).await {
        Ok(diff) => Response::ok(req.id, json!({ "diff": diff })),
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

async fn agent_logs(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    let limit = req
        .params
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    match state.runtime.logs(agent_id, limit).await {
        Ok(logs) => {
            let messages: Vec<Value> = logs
                .into_iter()
                .map(|(role, content, at)| json!({ "role": role, "content": content, "at": at }))
                .collect();
            // `partial`: lo que el agente lleva escrito del mensaje en curso (P11.5.S3).
            let partial = state.bus.partial(&agent_id.to_string());
            Response::ok(req.id, json!({ "messages": messages, "partial": partial }))
        }
        Err(e) => Response::error(req.id, "agent_error", e.0),
    }
}

/// Exporta la conversación completa a `<proyecto>/.symphony/exports/<agente>-<fecha>.md`
/// (`.symphony/` está en `.gitignore`: no ensucia el repo ni los commits del chat).
async fn agent_export(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    let logs = match state.runtime.logs(agent_id, None).await {
        Ok(l) => l,
        Err(e) => return Response::error(req.id, "agent_error", e.0),
    };
    let meta = match state.reader.lock() {
        Ok(c) => (|| -> Result<_, String> {
            let a = repo::get_agent(&c, agent_id).map_err(|e| e.to_string())?;
            let task = repo::get_task(&c, a.task_id).map_err(|e| e.to_string())?;
            let project = repo::get_project(&c, a.project_id).map_err(|e| e.to_string())?;
            let tools = crate::views::activity(&c, &agent_id.to_string(), 100_000)
                .map_err(|e| e.to_string())?;
            Ok((a.number, task, project, tools))
        })(),
        Err(_) => Err("lector de la base no disponible".to_string()),
    };
    let (number, task, project, tools) = match meta {
        Ok(m) => m,
        Err(e) => return Response::error(req.id, "store_error", e),
    };
    let is_chat = task.code == repo::CHAT_TASK_CODE;
    let label = if is_chat {
        "chat general".to_string()
    } else {
        format!("agente #{number}")
    };
    let now = now_ms();
    let md = crate::export::markdown(
        &crate::export::Meta {
            title: if is_chat { "Chat general" } else { &task.title },
            project: &project.name,
            agent: &label,
        },
        now,
        &logs,
        tools.as_array().map_or(&[][..], Vec::as_slice),
    );
    let dir = std::path::Path::new(&project.root_path)
        .join(".symphony")
        .join("exports");
    let prefix = if is_chat {
        "chat".to_string()
    } else {
        format!("agente-{number}")
    };
    let path = dir.join(crate::export::file_name(&prefix, now));
    let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, md));
    match written {
        Ok(()) => Response::ok(
            req.id,
            json!({ "path": path.display().to_string(), "messages": logs.len() }),
        ),
        Err(e) => Response::error(req.id, "export_failed", format!("no se pudo escribir: {e}")),
    }
}

/// «Abrir en el CLI» (ADR-0005). `open: false` solo devuelve el comando.
async fn agent_attach(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    let open = req
        .params
        .get("open")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let (spec, cli) = match state.runtime.attach_spec(agent_id) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "attach_unavailable", e.0),
    };
    let command = crate::attach::command_line(&spec);
    let opened = if open {
        crate::attach::open_terminal(&spec, &format!("Symphony · {cli}"))
    } else {
        Err("no se pidió abrir una terminal".into())
    };
    if opened.is_ok()
        && let Err(e) = state.runtime.note_attached(agent_id, cli).await
    {
        tracing::warn!(error = %e.0, "no se pudo anotar el attach en la conversación");
    }
    Response::ok(
        req.id,
        json!({
            "cli": cli,
            "command": command,
            "opened": opened.is_ok(),
            "error": opened.err(),
        }),
    )
}

/// Enum de DB en un parámetro: ausente → `default`; inválido → error (nunca el default en silencio).
fn enum_param<T>(p: &Value, key: &str, default: T) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(default),
        Some(v) => v
            .as_str()
            .ok_or_else(|| format!("`{key}` tiene que ser texto"))?
            .parse()
            .map_err(|e: T::Err| format!("`{key}`: {e}")),
    }
}

fn read_view(
    req: Request,
    state: &State,
    f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<Value>,
) -> Response {
    let res = match state.reader.lock() {
        Ok(conn) => f(&conn),
        Err(_) => {
            return Response::error(req.id, "store_error", "lector de la base no disponible");
        }
    };
    match res {
        Ok(v) => Response::ok(req.id, v),
        Err(e) => Response::error(req.id, "store_error", e.to_string()),
    }
}

/// El original de un objeto de contexto por su `ctx://`.
fn context_raw(req: Request, state: &State) -> Response {
    let Some(uri) = req.params.get("uri").and_then(Value::as_str) else {
        return Response::error(req.id, "invalid_params", "falta `uri`");
    };
    // `ctx://file/…` es relativo al proyecto: con `project_id` o `project_root` se acota;
    // sin ellos queda el más reciente (compatibilidad con `symphony context raw` antiguos).
    let project =
        if req.params.get("project_id").is_some() || req.params.get("project_root").is_some() {
            resolve_project(state, &req.params)
                .ok()
                .map(|p| p.id.to_string())
        } else {
            None
        };
    let objects = symphony_object_store::ObjectStore::new(
        symphony_core::SymphonyHome::at(&state.home).objects_dir(),
    );
    let out = match state.reader.lock() {
        Ok(c) => crate::context_views::raw(&c, &objects, project.as_deref(), uri),
        Err(_) => Err("lector de la base no disponible".to_string()),
    };
    match out {
        Ok(v) => Response::ok(req.id, v),
        Err(e) => Response::error(req.id, "context_not_found", e),
    }
}

/// `context.search|retrieve|lines` del broker MCP (P09.S8): lee el contexto del proyecto y deja
/// constancia en `context_retrievals` del run que preguntó (`run_id`, si viene y existe).
async fn context_mcp(req: Request, state: &State) -> Response {
    use crate::context_mcp as mcp;
    let p = &req.params;
    let project = match resolve_project(state, p) {
        Ok(pr) => pr.id.to_string(),
        Err(e) => return Response::error(req.id, "project_not_found", e),
    };
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    let n = |k: &str| p.get(k).and_then(Value::as_i64);
    let objects = symphony_object_store::ObjectStore::new(
        symphony_core::SymphonyHome::at(&state.home).objects_dir(),
    );
    let answer = match state.reader.lock() {
        Ok(c) => match req.method.as_str() {
            "context.search" => match s("query") {
                Some(q) => mcp::search(&c, &project, q, s("uri"), n("limit")),
                None => Err(("invalid_params", "falta `query`".to_string())),
            },
            "context.retrieve" => match s("uri") {
                Some(u) => mcp::retrieve(&c, &objects, &project, u),
                None => Err(("invalid_params", "falta `uri`".to_string())),
            },
            _ => match (s("uri"), n("from"), n("to")) {
                (Some(u), Some(from), Some(to)) => mcp::lines(&c, &objects, &project, u, from, to),
                _ => Err(("invalid_params", "faltan `uri`, `from` y `to`".to_string())),
            },
        },
        Err(_) => Err(("store_error", "lector de la base no disponible".to_string())),
    };
    let answer = match answer {
        Ok(a) => a,
        Err((code, msg)) => return Response::error(req.id, code, msg),
    };
    if let Some(run) = s("run_id").and_then(|r| r.parse::<symphony_core::RunId>().ok()) {
        let now = now_ms();
        let retrievals = answer.retrievals;
        // Un run que ya no existe (FK) no tiene que estropear la respuesta: se descarta.
        let _ = state
            .writer
            .write(Box::new(move |t| {
                if retrievals.iter().any(|r| r.found) {
                    let _ = symphony_store::repo::mark_needed_retrieval(t, run);
                }
                for r in &retrievals {
                    let _ = symphony_store::context::record_retrieval(
                        t,
                        run,
                        &r.object_id,
                        r.operation,
                        r.query.as_deref(),
                        Some(r.tokens),
                        r.found,
                        now,
                    );
                }
                Ok(())
            }))
            .await;
    }
    Response::ok(req.id, answer.value)
}

/// `skills.shared` y `mcp.list` (P09.S9): escanea los archivos, deja al día el índice y lista
/// con el interruptor de cada uno. Lo inválido de `mcp.toml` va en `warnings`.
async fn shared_list(req: Request, state: &State) -> Response {
    use crate::shared;
    use symphony_store::shared as index;
    let project = match resolve_project(state, &req.params) {
        Ok(pr) => pr,
        Err(e) => return Response::error(req.id, "project_not_found", e),
    };
    let root = PathBuf::from(&project.root_path);
    let pid = project.id.to_string();
    let skills = shared::scan_skills(
        symphony_core::SymphonyHome::user_for(&state.home).root(),
        Some(&root),
    );
    let mut warnings = Vec::new();
    let servers = shared::scan_mcp(
        symphony_core::SymphonyHome::user_for(&state.home).root(),
        Some(&root),
        &mut warnings,
    );
    let found_skills: Vec<_> = skills.iter().map(shared::SkillDef::found).collect();
    let found_servers: Vec<_> = servers.iter().map(shared::McpDef::found).collect();
    // Con un `mcp.toml` roto no se borra nada: el interruptor del usuario no se pierde.
    let prune = warnings.is_empty();
    let (p, now) = (pid.clone(), now_ms());
    let synced = state
        .writer
        .write(Box::new(move |t| {
            index::sync_skills(t, &p, &found_skills, now, prune)?;
            index::sync_mcp(t, &p, &found_servers, prune)?;
            Ok(())
        }))
        .await;
    if let Err(e) = synced {
        return Response::error(req.id, "store_error", e.to_string());
    }
    let conn = match state.reader.lock() {
        Ok(c) => c,
        Err(_) => return Response::error(req.id, "store_error", "lector no disponible"),
    };
    if req.method == "mcp.list" {
        let rows = match index::list_mcp(&conn, &pid) {
            Ok(r) => r,
            Err(e) => return Response::error(req.id, "store_error", e.to_string()),
        };
        let list: Vec<Value> = rows
            .iter()
            .map(|r| {
                // El archivo es la fuente: lo que no se registra por invocación se avisa.
                let note = if r.share_mode == "SHARED" {
                    Some("instancia compartida sin soporte: no se registra")
                } else {
                    None
                };
                json!({
                    "name": r.name, "scope": r.scope, "transport": r.transport,
                    "share_mode": r.share_mode, "command": r.command, "url": r.url,
                    "enabled": r.enabled, "note": note,
                })
            })
            .collect();
        return Response::ok(req.id, json!({ "servers": list, "warnings": warnings }));
    }
    let rows = match index::list_skills(&conn, &pid) {
        Ok(r) => r,
        Err(e) => return Response::error(req.id, "store_error", e.to_string()),
    };
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            let def = skills
                .iter()
                .find(|s| s.name == r.name && s.scope == r.scope);
            let shadowed = r.scope == "USER"
                && skills
                    .iter()
                    .any(|s| s.scope == "PROJECT" && s.name == r.name);
            json!({
                "name": r.name, "scope": r.scope, "path": r.path, "enabled": r.enabled,
                "description": def.map(|d| d.description.clone()),
                "providers": def.map(|d| d.providers.clone()).unwrap_or_default(),
                "shadowed": shadowed,
            })
        })
        .collect();
    Response::ok(req.id, json!({ "skills": list }))
}

/// `skills.set_enabled` y `mcp.set_enabled`: `{name, enabled}` sobre el proyecto.
async fn shared_toggle(req: Request, state: &State) -> Response {
    use symphony_store::shared as index;
    let p = &req.params;
    let (Some(name), Some(enabled)) = (
        p.get("name").and_then(Value::as_str).map(str::to_string),
        p.get("enabled").and_then(Value::as_bool),
    ) else {
        return Response::error(req.id, "invalid_params", "faltan `name` y `enabled`");
    };
    let project = match resolve_project(state, p) {
        Ok(pr) => pr.id.to_string(),
        Err(e) => return Response::error(req.id, "project_not_found", e),
    };
    let is_skill = req.method == "skills.set_enabled";
    let (tx, rx) = tokio::sync::oneshot::channel();
    let written = state
        .writer
        .write(Box::new(move |t| {
            let n = if is_skill {
                index::set_skill_enabled(t, &project, &name, enabled)?
            } else {
                index::set_mcp_enabled(t, &project, &name, enabled)?
            };
            let _ = tx.send(n);
            Ok(())
        }))
        .await;
    match (written, rx.await) {
        (Ok(()), Ok(0)) => Response::error(
            req.id,
            "not_found",
            "no hay una skill o un servidor con ese nombre (revisa `symphony skills` o `symphony mcp list`)",
        ),
        (Ok(()), Ok(n)) => Response::ok(req.id, json!({ "updated": n, "enabled": enabled })),
        (Err(e), _) => Response::error(req.id, "store_error", e.to_string()),
        (_, Err(_)) => Response::error(req.id, "internal", "no se pudo actualizar"),
    }
}

fn agent_view(
    req: Request,
    state: &State,
    f: impl FnOnce(&rusqlite::Connection, &str) -> rusqlite::Result<Value>,
) -> Response {
    match resolve_agent_id(state, &req.params) {
        Ok(id) => {
            let id = id.to_string();
            read_view(req, state, |c| f(c, &id))
        }
        Err(e) => Response::error(req.id, "agent_not_found", e),
    }
}

fn agent_view_with_objects(req: Request, state: &State) -> Response {
    match resolve_agent_id(state, &req.params) {
        Ok(id) => {
            let id = id.to_string();
            let result = state
                .reader
                .lock()
                .ok()
                .map(|c| crate::views::processes(&c, &id, &state.objects));
            match result {
                Some(Ok(processes)) => {
                    Response::ok(req.id, json!({"agent_id":id,"processes":processes}))
                }
                Some(Err(e)) => Response::error(req.id, "store_error", e.to_string()),
                None => Response::error(req.id, "store_error", "lector de la base no disponible"),
            }
        }
        Err(e) => Response::error(req.id, "agent_not_found", e),
    }
}

async fn provider_set_enabled(req: Request, state: &State) -> Response {
    let p = &req.params;
    let (Some(id), Some(enabled)) = (
        p.get("id").and_then(Value::as_str).map(str::to_string),
        p.get("enabled").and_then(Value::as_bool),
    ) else {
        return Response::error(req.id, "invalid_params", "faltan `id` y `enabled`");
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    let target = id.clone();
    let written = state
        .writer
        .write(Box::new(move |t| {
            let n = t.execute(
                "UPDATE providers SET enabled = ?2 WHERE id = ?1",
                rusqlite::params![target, i64::from(enabled)],
            )?;
            let _ = tx.send(n);
            Ok(())
        }))
        .await;
    match (written, rx.await) {
        (Ok(()), Ok(1)) => Response::ok(req.id, json!({ "id": id, "enabled": enabled })),
        (Ok(()), _) => Response::error(
            req.id,
            "provider_not_found",
            format!("no existe el proveedor `{id}`"),
        ),
        (Err(e), _) => Response::error(req.id, "store_error", e.to_string()),
    }
}

fn project_root_param(p: &Value) -> PathBuf {
    match p.get("project_root").and_then(Value::as_str) {
        Some(r) => PathBuf::from(r),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

fn resolve_project(state: &State, p: &Value) -> Result<repo::Project, String> {
    if let Some(id) = p.get("project_id").and_then(Value::as_str) {
        let conn = state.reader.lock().map_err(|_| "lector no disponible")?;
        let pid = id
            .parse::<symphony_core::ProjectId>()
            .map_err(|e| e.to_string())?;
        return repo::get_project(&conn, pid).map_err(|e| e.to_string());
    }
    let root = project_root_param(p);
    let probe = root.clone();
    let repo_root = symphony_git::Repo::discover(&probe)
        .map(|r| r.root().display().to_string())
        .unwrap_or_else(|_| root.display().to_string());
    let conn = state.reader.lock().map_err(|_| "lector no disponible")?;
    repo::project_by_root(&conn, &repo_root)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no hay un proyecto registrado para `{repo_root}`"))
}

async fn fact_set(req: Request, state: &State) -> Response {
    let p = &req.params;
    let (key, value) = match (
        p.get("key").and_then(Value::as_str),
        p.get("value").and_then(Value::as_str),
    ) {
        (Some(k), Some(v)) if !k.trim().is_empty() && !v.trim().is_empty() => {
            (k.trim().to_string(), v.trim().to_string())
        }
        _ => return Response::error(req.id, "invalid_params", "faltan `key` y `value`"),
    };
    let kind = p
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("DECISION")
        .to_ascii_uppercase();
    if !matches!(
        kind.as_str(),
        "ARCHITECTURE" | "DECISION" | "CONSTRAINT" | "CONVENTION"
    ) {
        return Response::error(
            req.id,
            "invalid_params",
            "`kind` tiene que ser ARCHITECTURE, DECISION, CONSTRAINT o CONVENTION",
        );
    }
    let project = match resolve_project(state, p) {
        Ok(pr) => pr,
        Err(e) => return Response::error(req.id, "project_not_found", e),
    };
    let project_id = project.id.to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let now = now_ms();
    let (k, v, kd) = (key.clone(), value.clone(), kind.clone());
    let written = state
        .writer
        .write(Box::new(move |t| {
            let row =
                symphony_store::context::set_fact(t, &project_id, &k, &v, &kd, None, None, now)?;
            let _ = tx.send(row);
            Ok(())
        }))
        .await;
    match (written, rx.await) {
        (Ok(()), Ok(fact)) => Response::ok(
            req.id,
            json!({
                "id": fact.id,
                "project_id": fact.project_id,
                "key": fact.key,
                "value": fact.value,
                "kind": fact.kind,
                "status": fact.status,
                "created_at": fact.created_at,
            }),
        ),
        (Err(e), _) => Response::error(req.id, "store_error", e.to_string()),
        (_, Err(_)) => Response::error(req.id, "internal", "no se pudo registrar el hecho"),
    }
}

fn fact_list(req: Request, state: &State) -> Response {
    let p = &req.params;
    let project = match resolve_project(state, p) {
        Ok(pr) => pr,
        Err(e) => return Response::error(req.id, "project_not_found", e),
    };
    let all = p.get("all").and_then(Value::as_bool).unwrap_or(false);
    let status = if all {
        None
    } else {
        p.get("status").and_then(Value::as_str).or(Some("CURRENT"))
    };
    let facts = match state.reader.lock() {
        Ok(conn) => {
            match symphony_store::context::list_facts(&conn, &project.id.to_string(), status) {
                Ok(f) => f,
                Err(e) => return Response::error(req.id, "store_error", e.to_string()),
            }
        }
        Err(_) => return Response::error(req.id, "store_error", "lector no disponible"),
    };
    let list: Vec<Value> = facts
        .into_iter()
        .map(|f| {
            json!({
                "id": f.id,
                "project_id": f.project_id,
                "key": f.key,
                "value": f.value,
                "kind": f.kind,
                "status": f.status,
                "superseded_by_id": f.superseded_by_id,
                "created_at": f.created_at,
            })
        })
        .collect();
    Response::ok(req.id, json!({ "facts": list }))
}

/// `config.ui` (P17.S4): si la TUI puede animar la mascota del chat. Manda `[ui]` de la config
/// del usuario (`~/.symphony/config.toml`); `.symphony/project.toml` la puede pisar por proyecto.
fn config_ui(req: Request, state: &State) -> Response {
    let root = project_root_param(&req.params);
    let user = symphony_core::SymphonyHome::user_for(&state.home);
    let config = match symphony_core::load_or_create(&user) {
        Ok(c) => c,
        Err(e) => return Response::error(req.id, "config_error", e.to_string()),
    };
    // El override vive en la raíz del repo (`.symphony/project.toml`); fuera de un repo
    // no hay project.toml que aplique.
    let repo_root = match symphony_git::Repo::discover(&root) {
        Ok(repo) => repo.root().to_path_buf(),
        Err(_) => return Response::ok(req.id, json!({ "animations": config.ui.animations })),
    };
    let project = match symphony_core::load_project(&repo_root) {
        Ok(p) => p,
        Err(e) => return Response::error(req.id, "config_error", e.to_string()),
    };
    let animations = project.map_or(config.ui.animations, |p| {
        p.ui.map_or(config.ui.animations, |u| u.animations)
    });
    Response::ok(req.id, json!({ "animations": animations }))
}

/// Launch (FLOW §4.1): ¿es un repo?, ¿está inicializado?, ¿hay algo que recuperar?
async fn project_status(req: Request, state: &State) -> Response {
    let root = project_root_param(&req.params);
    let probe = root.clone();
    let found = tokio::task::spawn_blocking(move || {
        let repo = symphony_git::Repo::discover(&probe)?;
        let branch = repo.current_branch()?;
        Ok::<_, symphony_git::GitError>((repo.root().to_path_buf(), branch))
    })
    .await;
    let Ok(Ok((repo_root, branch))) = found else {
        return Response::ok(
            req.id,
            json!({ "path": root.display().to_string(), "is_repo": false }),
        );
    };
    let root_text = repo_root.display().to_string();
    let config = match symphony_core::load_project(&repo_root) {
        Ok(c) => c,
        Err(e) => return Response::error(req.id, "config_error", e.to_string()),
    };
    let dir_name = repo_root
        .file_name()
        .map_or_else(|| root_text.clone(), |n| n.to_string_lossy().into_owned());
    let known = state.reader.lock().ok().and_then(|conn| {
        let project = repo::project_by_root(&conn, &root_text).ok().flatten()?;
        let open: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM recovery_items WHERE project_id = ?1 AND status = 'OPEN'",
                [project.id.to_string()],
                |r| r.get(0),
            )
            .unwrap_or(0);
        Some((project.id.to_string(), open))
    });
    Response::ok(
        req.id,
        json!({
            "path": root.display().to_string(),
            "is_repo": true,
            "root": root_text,
            "name": config.as_ref().map_or(dir_name, |c| c.project.name.clone()),
            "branch": branch,
            "initialized": config.is_some(),
            "project_id": known.as_ref().map(|k| k.0.clone()),
            "recovery_open": known.map_or(0, |k| k.1),
        }),
    )
}

/// First-run (FLOW §4.2): guarda nombre, perfil de rendimiento y failover en `project.toml`.
async fn project_init(req: Request) -> Response {
    let p = &req.params;
    let root = project_root_param(p);
    let performance = match enum_param(
        p,
        "performance",
        symphony_core::PerformanceProfile::Balanced,
    ) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let failover = match enum_param(p, "failover", symphony_core::FailoverPolicy::Any) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let kind = match enum_param(p, "kind", symphony_core::ProjectKind::Code) {
        Ok(v) => v,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let git_init = p.get("git_init").and_then(Value::as_bool).unwrap_or(false);
    let name = p.get("name").and_then(Value::as_str).map(str::to_string);
    let done = tokio::task::spawn_blocking(move || {
        // Una carpeta sin git (documentos, video…) puede arrancar uno: los worktrees y los
        // checkpoints lo necesitan (ADR-0020).
        let repo = match symphony_git::Repo::discover(&root) {
            Ok(repo) => repo,
            Err(_) if git_init => symphony_git::Repo::init(&root, "main").map_err(|e| e.to_string())?,
            Err(e) => {
                return Err(format!(
                    "{e}: esta carpeta no es un repositorio git; usa `git_init` (en la CLI, `symphony init --git-init`) para crear uno"
                ));
            }
        };
        let branch = repo
            .current_branch()
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| "main".into());
        let dir_name = repo
            .root()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "proyecto".into());
        let name = name.filter(|n| !n.trim().is_empty()).unwrap_or(dir_name);
        symphony_core::init_project(
            repo.root(),
            &symphony_core::ProjectInit {
                name: name.trim(),
                default_branch: &branch,
                kind,
                performance,
                failover,
                harness_style: symphony_core::HarnessStyle::Flintstone,
                animations: true,
                compact_every_tasks: 3,
            },
        )
        .map(|c| (repo.root().display().to_string(), c.project.name))
        .map_err(|e| e.to_string())
    })
    .await;
    match done {
        Ok(Ok((root, name))) => Response::ok(
            req.id,
            json!({ "root": root, "name": name, "kind": kind.as_str() }),
        ),
        Ok(Err(e)) => Response::error(req.id, "init_failed", e),
        Err(e) => Response::error(req.id, "init_failed", e.to_string()),
    }
}

fn project_id_param(state: &State, p: &Value) -> Option<String> {
    let root = p.get("project_root").and_then(Value::as_str)?;
    let conn = state.reader.lock().ok()?;
    repo::project_by_root(&conn, root)
        .ok()
        .flatten()
        .map(|pr| pr.id.to_string())
}

fn recovery_list(req: Request, state: &State) -> Response {
    let project = project_id_param(state, &req.params);
    if req.params.get("project_root").is_some() && project.is_none() {
        // Proyecto que Symphony todavía no conoce: nada que recuperar.
        return Response::ok(req.id, json!({ "items": [] }));
    }
    read_view(req, state, |c| {
        crate::views::recovery(c, project.as_deref()).map(|v| json!({ "items": v }))
    })
}

/// Acciones del Recovery Center (FLOW §16): `restart`, `reclaim`, `stop` o `dismiss`.
async fn recovery_act(req: Request, state: &State) -> Response {
    let p = &req.params;
    let (Some(id), Some(action)) = (
        p.get("id").and_then(Value::as_str).map(str::to_string),
        p.get("action").and_then(Value::as_str).map(str::to_string),
    ) else {
        return Response::error(req.id, "invalid_params", "faltan `id` y `action`");
    };
    let item = state
        .reader
        .lock()
        .ok()
        .and_then(|c| crate::views::recovery_item(&c, &id).ok().flatten());
    let Some((agent, _kind)) = item else {
        return Response::error(
            req.id,
            "recovery_not_found",
            "ese problema ya no está abierto",
        );
    };
    let agent = agent.and_then(|a| a.parse::<symphony_core::AgentId>().ok());
    let close = |resolution: Option<&'static str>| {
        let id = id.clone();
        state.writer.write(Box::new(move |t| {
            repo::close_recovery_item(t, &id, resolution, now_ms())?;
            Ok(())
        }))
    };
    let result = match (action.as_str(), agent) {
        ("dismiss", _) => close(None).await.map_err(|e| e.to_string()),
        ("restart", Some(a)) => state.runtime.restart(a).await.map(drop).map_err(|e| e.0),
        ("reclaim", Some(a)) => state.runtime.reclaim(a).await.map(drop).map_err(|e| e.0),
        ("stop", Some(a)) => match state.runtime.stop(a).await {
            Ok(()) => close(Some("ARCHIVE")).await.map_err(|e| e.to_string()),
            Err(e) => Err(e.0),
        },
        ("restart" | "reclaim" | "stop", None) => Err(format!(
            "`{action}` necesita un agente; este problema no tiene uno"
        )),
        _ => {
            return Response::error(
                req.id,
                "invalid_params",
                format!("acción desconocida: `{action}` (restart, reclaim, stop, dismiss)"),
            );
        }
    };
    match result {
        Ok(()) => Response::ok(req.id, json!({ "ok": true })),
        Err(e) => Response::error(req.id, "recovery_failed", e),
    }
}

/// Detecta los CLIs (fuera del runtime: lanza procesos) y guarda el resultado.
async fn refresh_providers(
    writer: &symphony_store::WriterHandle,
) -> Result<(), symphony_store::StoreError> {
    // Detectar no depende de los permisos: se usan los predeterminados.
    let detected = tokio::task::spawn_blocking(|| {
        crate::providers::detect_all(&crate::providers::builtin(&Default::default()))
    })
    .await
    .unwrap_or_default();
    crate::providers::save(writer, detected, now_ms()).await
}

/// Tope de `days` en `usage.get`: cubre cualquier historial razonable y, pasado a
/// milisegundos, queda lejos del desbordamiento de `i64` (auditoría P13.S5).
const USAGE_MAX_DAYS: i64 = 3650;

/// Uso de tokens de los últimos `days` días (por defecto 7), informado y estimado por separado.
fn usage_get(req: Request, state: &State) -> Response {
    let days = match req.params.get("days") {
        None | Some(Value::Null) => 7,
        Some(v) => match v.as_i64() {
            Some(d) if (1..=USAGE_MAX_DAYS).contains(&d) => d,
            _ => {
                return Response::error(
                    req.id,
                    "invalid_params",
                    format!("`days` debe ser un entero entre 1 y {USAGE_MAX_DAYS}"),
                );
            }
        },
    };
    let listed = state
        .reader
        .lock()
        .ok()
        .map(|c| crate::providers::usage(&c, days, now_ms()));
    match listed {
        Some(Ok(v)) => Response::ok(req.id, json!({ "days": days, "usage": v })),
        Some(Err(e)) => Response::error(req.id, "store_error", e.to_string()),
        None => Response::error(req.id, "store_error", "lector de la base no disponible"),
    }
}

/// Cuotas reales en vivo por proveedor (caché de 60 s, fallo silencioso a `unknown`, P22.A4).
async fn usage_live(req: Request, state: &State) -> Response {
    let providers: Vec<String> = req
        .params
        .get("providers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| {
            crate::quotas::KNOWN_PROVIDERS
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        });
    let snapshots = state.runtime.refresh_quotas(providers).await;
    let now_s = crate::quotas::now_secs();
    let mut payload = match state.reader.lock() {
        Ok(conn) => crate::quotas::list_to_ipc_json(&snapshots, Some(&conn), now_s),
        Err(_) => crate::quotas::list_to_ipc_json(&snapshots, None, now_s),
    };
    let used = used_tokens_24h(state).await;
    for quota in payload["quotas"].as_array_mut().into_iter().flatten() {
        crate::quotas::attach_estimate(quota, &used);
    }
    Response::ok(req.id, payload)
}

/// Tokens de las últimas 24 h por proveedor, sumando todos los proyectos: la cuota es de la
/// cuenta, no de una carpeta. Un proyecto que no se puede leer se salta.
async fn used_tokens_24h(state: &State) -> std::collections::HashMap<String, i64> {
    let home = state.home.clone();
    let since = now_ms() - DAY_MS;
    tokio::task::spawn_blocking(move || {
        let registry = symphony_core::SymphonyHome::user_for(&home)
            .root()
            .join("symphony.db");
        let mut dbs: std::collections::BTreeSet<PathBuf> =
            symphony_store::split::list_projects(&registry)
                .unwrap_or_default()
                .into_iter()
                .map(|(_, root)| Path::new(&root).join(".symphony/symphony.db"))
                .chain([symphony_core::SymphonyHome::at(&home).db_path()])
                .filter_map(|p| p.canonicalize().ok())
                .collect();
        let mut used = std::collections::HashMap::new();
        while let Some(db) = dbs.pop_first() {
            let rows = SqliteConnection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()
                .and_then(|c| symphony_store::health::usage_since(&c, since).ok());
            for u in rows.into_iter().flatten() {
                *used.entry(u.provider_id).or_insert(0) += u.tokens_in + u.tokens_out;
            }
        }
        used
    })
    .await
    .unwrap_or_default()
}

fn usage_global(req: Request, state: &State) -> Response {
    let user_home = symphony_core::SymphonyHome::user_for(&state.home);
    match global_usage(user_home.root()) {
        Ok(data) => Response::ok(req.id, json!(data)),
        Err(error) => Response::error(req.id, "usage_global_error", error),
    }
}

fn global_usage(user_home: &Path) -> Result<GlobalUsage, String> {
    let registry = user_home.join("symphony.db");
    if !registry.is_file() {
        return Ok(GlobalUsage {
            projects: Vec::new(),
            incomplete_projects: Vec::new(),
        });
    }
    let projects = symphony_store::split::list_projects(&registry).map_err(|e| e.to_string())?;
    let mut project_usage = Vec::new();
    let mut incomplete = Vec::new();
    for (_, root) in projects {
        let db = Path::new(&root).join(".symphony/symphony.db");
        let conn = match SqliteConnection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => conn,
            Err(_) => {
                incomplete.push(root);
                continue;
            }
        };
        let rows = (|| {
            let providers = conn.prepare(
                "SELECT provider_id, model_id, COALESCE(SUM(COALESCE(tokens_in, 0) + COALESCE(tokens_out, 0)), 0)
                 FROM usage_records WHERE recorded_at >= CAST(strftime('%s', 'now', 'start of month') AS INTEGER) * 1000
                 GROUP BY provider_id, model_id",
            )?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let daily = conn.prepare(
                "SELECT strftime('%Y-%m-%d', recorded_at / 1000, 'unixepoch'),
                        COALESCE(SUM(COALESCE(tokens_in, 0) + COALESCE(tokens_out, 0)), 0)
                 FROM usage_records WHERE recorded_at >= CAST(strftime('%s', 'now', 'start of month') AS INTEGER) * 1000
                 GROUP BY 1 ORDER BY 1",
            )?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, rusqlite::Error>((providers, daily))
        })();
        let (provider_rows, daily_rows) = match rows {
            Ok(rows) => rows,
            Err(_) => {
                incomplete.push(root);
                continue;
            }
        };
        project_usage.push(GlobalProjectUsage {
            root_path: root,
            providers: provider_rows
                .into_iter()
                .map(|(provider_id, model_id, tokens)| GlobalProviderUsage {
                    provider_id,
                    model_id,
                    tokens: u64::try_from(tokens).unwrap_or(0),
                })
                .collect(),
            daily: daily_rows
                .into_iter()
                .map(|(date, tokens)| DailyTokens {
                    date,
                    tokens: u64::try_from(tokens).unwrap_or(0),
                })
                .collect(),
        });
    }
    Ok(GlobalUsage {
        projects: project_usage,
        incomplete_projects: incomplete,
    })
}

fn git_repo(state: &State) -> Result<symphony_git::Repo, symphony_git::GitError> {
    let root = state
        .home
        .parent()
        .ok_or_else(|| symphony_git::GitError::Parse {
            args: "rev-parse --show-toplevel".into(),
            detail: "ruta de proyecto inválida".into(),
        })?;
    symphony_git::Repo::discover(root)
}

fn git_branches(req: Request, state: &State) -> Response {
    match git_repo(state).and_then(|repo| repo.branches()) {
        Ok(branches) => Response::ok(
            req.id,
            json!(GitBranches {
                branches: branches
                    .into_iter()
                    .map(|b| GitBranch {
                        name: b.name,
                        current: b.current,
                        ahead: b.ahead,
                        behind: b.behind,
                        merged: b.merged,
                    })
                    .collect(),
            }),
        ),
        Err(error) => Response::error(req.id, "git_error", error.to_string()),
    }
}

fn git_checkout(req: Request, state: &State) -> Response {
    let request: GitBranchRequest = match serde_json::from_value::<GitBranchRequest>(req.params) {
        Ok(request) if !request.branch.is_empty() => request,
        _ => return Response::error(req.id, "invalid_params", "falta `branch`"),
    };
    match git_repo(state).and_then(|repo| repo.checkout(&request.branch)) {
        Ok(()) => Response::ok(
            req.id,
            json!(GitBranchResult {
                branch: request.branch
            }),
        ),
        Err(error) => Response::error(req.id, "git_error", error.to_string()),
    }
}

fn git_delete_branch(req: Request, state: &State) -> Response {
    let request: GitBranchRequest = match serde_json::from_value::<GitBranchRequest>(req.params) {
        Ok(request) if !request.branch.is_empty() => request,
        _ => return Response::error(req.id, "invalid_params", "falta `branch`"),
    };
    match git_repo(state).and_then(|repo| repo.delete_branch(&request.branch, request.force)) {
        Ok(()) => Response::ok(
            req.id,
            json!(GitDeleteBranchResult {
                branch: request.branch,
                deleted: true,
            }),
        ),
        Err(symphony_git::GitError::BranchNotMerged(name)) => {
            Response::error(req.id, "branch_not_merged", name)
        }
        Err(error) => Response::error(req.id, "git_error", error.to_string()),
    }
}

async fn providers_list(req: Request, state: &State) -> Response {
    let asked = |k: &str| req.params.get(k).and_then(Value::as_bool).unwrap_or(false);
    // `refresh`: consulta la cuota real sin hacer esperar a quien la pide (la TUI usa una sola
    // conexión y se quedaría congelada); la ve en la siguiente lista.
    let (live, refresh) = (asked("live"), asked("refresh"));
    if live || refresh {
        let ready_ids: Vec<String> = state
            .reader
            .lock()
            .ok()
            .and_then(|c| repo::ready_providers(&c).ok())
            .unwrap_or_default();
        if !ready_ids.is_empty() {
            let rt = state.runtime.clone();
            let fetch = async move { rt.refresh_quotas(ready_ids).await };
            if live {
                let _ = fetch.await;
            } else {
                tokio::spawn(fetch);
            }
        }
    }
    let cfg = state.bus.health_config();
    let fresh = state.runtime.fresh_quotas();
    let now_s = crate::quotas::now_secs();
    let used = if live || refresh {
        used_tokens_24h(state).await
    } else {
        std::collections::HashMap::new()
    };
    let listed = state.reader.lock().ok().map(|c| {
        crate::providers::list(&c, &cfg, now_ms()).map(|mut v| {
            crate::quotas::attach_to_providers(&mut v, &fresh, Some(&c), now_s);
            for row in v.as_array_mut().into_iter().flatten() {
                crate::quotas::attach_estimate(&mut row["quota"], &used);
            }
            v
        })
    });
    match listed {
        Some(Ok(v)) => Response::ok(req.id, json!({ "providers": v })),
        Some(Err(e)) => Response::error(req.id, "store_error", e.to_string()),
        None => Response::error(req.id, "store_error", "lector de la base no disponible"),
    }
}

/// Un hook de un CLI (vía `symphony hook emit`) → eventos canónicos → bus.
/// En P05 la decisión es siempre `allow`; el scheduler (P08) podrá retener o denegar.
async fn hook_emit(req: Request, state: &State) -> Response {
    let p = &req.params;
    let text = |k: &str| {
        p.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let (Some(agent_id), Some(project_id)) = (text("agent_id"), text("project_id")) else {
        return Response::error(req.id, "invalid_params", "faltan `agent_id` o `project_id`");
    };
    let Some(payload) = p.get("payload").filter(|v| v.is_object()) else {
        return Response::error(
            req.id,
            "invalid_params",
            "`payload` tiene que ser el JSON del hook",
        );
    };
    let known = state
        .reader
        .lock()
        .ok()
        .and_then(|c| {
            c.query_row(
                "SELECT 1 FROM agents WHERE id = ?1 AND project_id = ?2",
                [&agent_id, &project_id],
                |_| Ok(()),
            )
            .ok()
        })
        .is_some();
    if !known {
        return Response::error(
            req.id,
            "unknown_agent",
            format!("el agente `{agent_id}` no existe en este proyecto"),
        );
    }
    // El esquema de hooks es común a Claude Code y Codex (P01 Test B). Con el
    // registro de adapters (P05.S6) se usa el `parse_hook` del proveedor.
    let mut events = symphony_adapter_common::hooks::parse_standard_hook(payload);
    // Una operación pesada pasa por el scheduler antes de empezar (P08.S3): puede esperar
    // su turno aquí mismo y, si el turno no llega, se rechaza con la razón.
    let denied = match text("run_id") {
        Some(run) => {
            gate_heavy_tool(state, &agent_id, &run, text("provider").as_deref(), &events).await
        }
        None => None,
    };
    if denied.is_some() {
        // Lo rechazado no empezó: no es un comando pendiente en el checkpoint.
        events.retain(|e| !matches!(e, AgentEvent::ToolRequested { .. }));
    }
    // Las que terminaron liberan su slot.
    if let Some(run) = text("run_id") {
        for e in &events {
            if let AgentEvent::ToolFinished {
                tool_use_id: Some(u),
                ..
            } = e
            {
                state.scheduling.release(&format!("{run}:{u}"));
            }
        }
    }
    let n = events.len();
    for event in events {
        let ev = BusEvent {
            project_id: project_id.clone(),
            agent_id: Some(agent_id.clone()),
            run_id: text("run_id"),
            source: EventSource::Hook,
            event,
            occurred_at: now_ms(),
        };
        if state.bus.publish(ev).await.is_err() {
            return Response::error(
                req.id,
                "store_closed",
                "la base de datos no acepta escrituras",
            );
        }
    }
    match denied {
        Some(reason) => Response::ok(
            req.id,
            json!({ "decision": "deny", "reason": reason, "events": n }),
        ),
        None => Response::ok(req.id, json!({ "decision": "allow", "events": n })),
    }
}

/// Turno para un comando del `shell` del harness (P23.B1). Los hooks ven esa herramienta como
/// `mcp__…` y la clasifican como red, y varios CLIs ni siquiera tienen hooks: sin esto ningún
/// `cargo test` del harness pasaba por la cola. El broker pide el turno antes de lanzar el
/// comando y avisa con `op.end` al terminar; si muere, el slot caduca (`LEASE_MS`).
async fn op_begin(req: Request, state: &State) -> Response {
    use crate::scheduling::{Submitted, Waited, denial_text};
    use symphony_core::AgentState;

    let text = |k: &str| req.params.get(k).and_then(Value::as_str).unwrap_or("");
    let (op, command) = (text("op").to_string(), text("command").to_string());
    let class = symphony_scheduler::classify("shell", Some(&command));
    let agent = text("agent_id").parse::<symphony_core::AgentId>().ok();
    let (false, true, Some(agent)) = (op.is_empty(), class.is_heavy(), agent) else {
        return Response::ok(req.id, json!({ "decision": "allow", "held": false }));
    };
    let known = state
        .reader
        .lock()
        .ok()
        .and_then(|c| repo::get_agent(&c, agent).ok());
    let Some(known) = known else {
        return Response::error(req.id, "unknown_agent", "el agente no existe");
    };
    let request = symphony_scheduler::Request {
        id: op.clone(),
        tag: op,
        agent: agent.to_string(),
        agent_label: format!("Agent #{}", known.number),
        class,
        priority: i32::try_from(known.priority).unwrap_or(0),
        command: Some(command),
        now_ms: now_ms(),
    };
    let queued = match state.scheduling.submit(request) {
        Submitted::Run { held } => {
            return Response::ok(req.id, json!({ "decision": "allow", "held": held }));
        }
        Submitted::Queued(q) => q,
    };
    let hold = state
        .scheduling
        .hold_for(req.params.get("provider").and_then(Value::as_str));
    let why = symphony_scheduler::explain(&queued.reason);
    let (scheduling, writer) = (state.scheduling.clone(), state.writer.clone());
    // En su propia tarea, como en `gate_heavy_tool`: si el request vence, el estado del agente
    // vuelve igual a RUNNING.
    let waited = tokio::spawn(async move {
        let set = |from: AgentState, to: AgentState, why: Option<String>| {
            writer.write(Box::new(move |t| {
                if repo::get_agent(t, agent).is_ok_and(|a| a.state == from) {
                    let _ = repo::set_agent_state(t, agent, to, why.as_deref(), now_ms());
                }
                Ok(())
            }))
        };
        let _ = set(AgentState::Running, AgentState::WaitingResource, Some(why)).await;
        let outcome = scheduling.wait(queued, hold).await;
        let _ = set(AgentState::WaitingResource, AgentState::Running, None).await;
        outcome
    })
    .await;
    match waited {
        Ok(Waited::TimedOut { reason }) => Response::ok(
            req.id,
            json!({ "decision": "deny", "reason": denial_text(&reason, hold) }),
        ),
        Ok(Waited::Granted { .. }) => {
            Response::ok(req.id, json!({ "decision": "allow", "held": true }))
        }
        Err(e) => {
            tracing::warn!(error = %e, "la espera de op.begin terminó sin cierre");
            Response::ok(req.id, json!({ "decision": "allow", "held": false }))
        }
    }
}

fn op_end(req: &Request, state: &State) -> Response {
    if let Some(op) = req.params.get("op").and_then(Value::as_str) {
        state.scheduling.release(op);
    }
    Response::ok(req.id.clone(), json!({ "ok": true }))
}

/// Decisión del scheduler sobre un `PreToolUse`: `None` deja correr; `Some(razón)` rechaza.
/// Registra la operación en `tool_calls` (`QUEUED`/`RUNNING`, `HOOK_HOLD`) y mientras espera
/// el agente queda en `WAITING_RESOURCE`.
async fn gate_heavy_tool(
    state: &State,
    agent_id: &str,
    run_id: &str,
    provider: Option<&str>,
    events: &[AgentEvent],
) -> Option<String> {
    use crate::scheduling::{Submitted, Waited, denial_text};
    use symphony_core::{AgentState, ToolCallId};

    let (use_id, tool, command) = events.iter().find_map(|e| match e {
        AgentEvent::ToolRequested {
            tool_use_id: Some(u),
            tool,
            kind,
            command,
        } if *kind != symphony_adapter_common::ToolKind::Edit => {
            Some((u.clone(), tool.clone(), command.clone()))
        }
        _ => None,
    })?;
    let class = symphony_scheduler::classify(&tool, command.as_deref());
    if !class.is_heavy() {
        return None;
    }
    let run: symphony_core::RunId = run_id.parse().ok()?;
    let agent: symphony_core::AgentId = agent_id.parse().ok()?;
    let id = ToolCallId::new();
    // Sin id propio de la herramienta o repetida: pasa sin retención (nunca se rompe al CLI).
    if !state.bus.adopt_tool_call(run, &use_id, id) {
        return None;
    }
    let (number, priority): (i64, i64) = state
        .reader
        .lock()
        .ok()
        .and_then(|c| {
            c.query_row(
                "SELECT number, priority FROM agents WHERE id = ?1",
                [agent_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()
        })
        .unwrap_or((0, 0));
    let now = now_ms();
    let req = symphony_scheduler::Request {
        id: format!("{run_id}:{use_id}"),
        tag: id.to_string(),
        agent: agent_id.to_string(),
        agent_label: format!("Agent #{number}"),
        class,
        priority: i32::try_from(priority).unwrap_or(0),
        command: command.clone(),
        now_ms: now,
    };
    let call = repo::NewToolCall {
        id,
        agent_id: agent,
        run_id: run,
        tool_name: tool,
        command,
        op_class: class.as_i64(),
    };
    // La escritura de un cambio de estado nunca es crítica: si el agente ya no está en el
    // estado esperado (murió, lo pausaron), se deja como está.
    let state_writer = state.writer.clone();
    let set_state = move |from: AgentState, to: AgentState, why: Option<String>| {
        let writer = state_writer.clone();
        async move {
            let _ = writer
                .write(Box::new(move |t| {
                    match repo::get_agent(t, agent) {
                        Ok(a) if a.state == from => {
                            if let Err(e) =
                                repo::set_agent_state(t, agent, to, why.as_deref(), now_ms())
                            {
                                tracing::warn!(error = %e, "el scheduler no pudo cambiar el estado del agente");
                            }
                        }
                        Ok(a) => tracing::debug!(state = %a.state, "el agente ya no está en el estado esperado"),
                        Err(e) => tracing::warn!(error = %e, "el scheduler no encontró al agente"),
                    }
                    Ok(())
                }))
                .await;
        }
    };

    match state.scheduling.submit(req) {
        Submitted::Run { .. } => {
            let _ = state
                .writer
                .write(Box::new(move |t| {
                    repo::insert_scheduled_tool_call(t, &call, None, now)?;
                    Ok(())
                }))
                .await;
            None
        }
        Submitted::Queued(q) => {
            let why = symphony_scheduler::explain(&q.reason);
            let blocker = q
                .reason
                .blocker()
                .and_then(|h| h.tag.parse::<ToolCallId>().ok());
            let stored = why.clone();
            let _ = state
                .writer
                .write(Box::new(move |t| {
                    repo::insert_scheduled_tool_call(t, &call, Some((&stored, blocker)), now)?;
                    Ok(())
                }))
                .await;
            set_state(AgentState::Running, AgentState::WaitingResource, Some(why)).await;

            let hold = state.scheduling.hold_for(provider);
            // La espera del turno y su cierre (arrancar o denegar la tool_call y devolver al
            // agente a RUNNING) van en su propia tarea: si el request IPC venciera y soltara
            // esta futura, el cierre ocurre igual y no queda nada QUEUED ni el agente en
            // WAITING_RESOURCE (auditoría P13.S5).
            let scheduling = state.scheduling.clone();
            let writer = state.writer.clone();
            let closing = tokio::spawn(async move {
                let outcome = scheduling.wait(q, hold).await;
                let denial = match &outcome {
                    Waited::Granted { .. } => None,
                    Waited::TimedOut { reason } => Some(denial_text(reason, hold)),
                };
                let (ended, text) = (now_ms(), denial.clone());
                let _ = writer
                    .write(Box::new(move |t| {
                        match &text {
                            None => repo::start_queued_tool_call(t, id, ended)?,
                            Some(reason) => repo::deny_queued_tool_call(t, id, reason, ended)?,
                        }
                        Ok(())
                    }))
                    .await;
                set_state(AgentState::WaitingResource, AgentState::Running, None).await;
                denial
            });
            match closing.await {
                Ok(denial) => denial,
                Err(e) => {
                    // La tarea no se cancela sola: un JoinError es un bug (panic) y el
                    // hook no debe pagarlo con un veto falso.
                    tracing::warn!(error = %e, "la espera del scheduler terminó sin cierre");
                    None
                }
            }
        }
    }
}

fn status(state: &State) -> Value {
    let recovery_open = state
        .reader
        .lock()
        .ok()
        .and_then(|conn| repo::open_recovery_count(&conn).ok());
    json!({
        "recovery_open": recovery_open,
        "pid": std::process::id(),
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL_VERSION,
        "uptime_ms": u64::try_from(state.started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "home": state.home.display().to_string(),
    })
}

// --- dependencias y milestones (P08.S5) ---------------------------------------------

/// Raíz git del proyecto del request (`project_root` o el directorio actual).
fn request_root(p: &Value) -> String {
    let root = match p.get("project_root").and_then(Value::as_str) {
        Some(r) => PathBuf::from(r),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    symphony_git::Repo::discover(&root)
        .map(|r| r.root().display().to_string())
        .unwrap_or_else(|_| root.display().to_string())
}

/// Una tarea por id o por código (`T-12`, dentro del proyecto de `project_root`).
fn resolve_task(state: &State, p: &Value, key: &str) -> Result<symphony_core::TaskId, String> {
    let reference = p
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("falta `{key}` (id o código de la tarea)"))?;
    if let Ok(id) = reference.parse() {
        return Ok(id);
    }
    let root = request_root(p);
    let conn = state
        .reader
        .lock()
        .map_err(|_| "lector de la base no disponible".to_string())?;
    let project = repo::project_by_root(&conn, &root)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "este proyecto todavía no tiene tareas".to_string())?;
    repo::task_by_code(&conn, project.id, reference)
        .map_err(|e| e.to_string())?
        .map(|t| t.id)
        .ok_or_else(|| format!("la tarea `{reference}` no existe en este proyecto"))
}

/// Proyecto del request.
fn request_project(state: &State, p: &Value) -> Result<symphony_core::ProjectId, String> {
    let root = request_root(p);
    let conn = state
        .reader
        .lock()
        .map_err(|_| "lector de la base no disponible".to_string())?;
    repo::project_by_root(&conn, &root)
        .map_err(|e| e.to_string())?
        .map(|p| p.id)
        .ok_or_else(|| "este proyecto todavía no tiene tareas".to_string())
}

fn dep_json(d: &symphony_store::deps::DepRow) -> Value {
    json!({
        "task_id": d.task_id.to_string(),
        "code": d.code,
        "title": d.title,
        "status": d.status.as_str(),
    })
}

type Slot<T> = std::sync::Arc<Mutex<Option<T>>>;

async fn task_depend(req: Request, state: &State) -> Response {
    let remove = req.method == "task.undepend";
    let (task, dep) = match (
        resolve_task(state, &req.params, "task"),
        resolve_task(state, &req.params, "depends_on"),
    ) {
        (Ok(t), Ok(d)) => (t, d),
        (Err(e), _) | (_, Err(e)) => return Response::error(req.id, "invalid_params", e),
    };
    let result: Slot<Result<Value, (&'static str, String)>> = Slot::default();
    let out = result.clone();
    let written = state
        .writer
        .write(Box::new(move |t| {
            let r = if remove {
                symphony_store::deps::remove_dependency(t, task, dep)
                    .map(|removed| json!({ "removed": removed }))
                    .map_err(|e| ("store_error", e.to_string()))
            } else {
                symphony_store::deps::add_dependency(t, task, dep, now_ms())
                    .map(|a| json!({ "waiting": a.waiting }))
                    .map_err(|e| match e {
                        symphony_store::deps::DepError::Repo(r) => ("store_error", r.to_string()),
                        other => ("invalid_dependency", other.to_string()),
                    })
            };
            if let Ok(mut o) = out.lock() {
                *o = Some(r);
            }
            Ok(())
        }))
        .await;
    if let Err(e) = written {
        return Response::error(req.id, "store_error", e.to_string());
    }
    match result.lock().ok().and_then(|mut r| r.take()) {
        Some(Ok(v)) => Response::ok(req.id, v),
        Some(Err((code, msg))) => Response::error(req.id, code, msg),
        None => Response::error(req.id, "store_error", "la escritura no devolvió resultado"),
    }
}

fn task_deps(req: Request, state: &State) -> Response {
    let task = match resolve_task(state, &req.params, "task") {
        Ok(t) => t,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let Ok(conn) = state.reader.lock() else {
        return Response::error(req.id, "store_error", "lector de la base no disponible");
    };
    match symphony_store::deps::dependencies_of(&conn, task) {
        Ok(rows) => {
            let unmet: Vec<Value> = rows
                .iter()
                .filter(|d| d.status != symphony_core::TaskStatus::Done)
                .map(dep_json)
                .collect();
            Response::ok(
                req.id,
                json!({
                    "task_id": task.to_string(),
                    "dependencies": rows.iter().map(dep_json).collect::<Vec<_>>(),
                    "unmet": unmet,
                }),
            )
        }
        Err(e) => Response::error(req.id, "store_error", e.to_string()),
    }
}

async fn task_resolve(req: Request, state: &State) -> Response {
    let (task, dep) = match (
        resolve_task(state, &req.params, "task"),
        resolve_task(state, &req.params, "dependency"),
    ) {
        (Ok(t), Ok(d)) => (t, d),
        (Err(e), _) | (_, Err(e)) => return Response::error(req.id, "invalid_params", e),
    };
    let action = match req
        .params
        .get("action")
        .and_then(Value::as_str)
        .map(str::parse::<crate::dependencies::Resolution>)
    {
        Some(Ok(a)) => a,
        Some(Err(e)) => return Response::error(req.id, "invalid_params", e),
        None => {
            return Response::error(
                req.id,
                "invalid_params",
                "falta `action` (ignore, replan o cancel)",
            );
        }
    };
    match crate::dependencies::resolve(&state.runtime, task, dep, action).await {
        Ok(r) => Response::ok(
            req.id,
            json!({ "agent_id": r.agent.to_string(), "released": r.released }),
        ),
        Err(e) => Response::error(req.id, "resolve_failed", e),
    }
}

fn milestone_json(m: &symphony_store::deps::Milestone) -> Value {
    json!({
        "id": m.id.to_string(),
        "name": m.name,
        "requires_approval": m.requires_approval,
        "status": m.status.as_str(),
        "decided_at": m.decided_at,
        "tasks_total": m.tasks_total,
        "tasks_done": m.tasks_done,
    })
}

async fn milestone_create(req: Request, state: &State) -> Response {
    let Some(name) = req
        .params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
    else {
        return Response::error(req.id, "invalid_params", "falta `name`");
    };
    let project = match request_project(state, &req.params) {
        Ok(p) => p,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let requires = req
        .params
        .get("requires_approval")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let id: Slot<symphony_core::MilestoneId> = Slot::default();
    let out = id.clone();
    let written = state
        .writer
        .write(Box::new(move |t| {
            let made = symphony_store::deps::create_milestone(t, project, &name, requires)?;
            if let Ok(mut o) = out.lock() {
                *o = Some(made);
            }
            Ok(())
        }))
        .await;
    match (written, id.lock().ok().and_then(|mut i| i.take())) {
        (Ok(()), Some(id)) => Response::ok(req.id, json!({ "id": id.to_string() })),
        (Err(e), _) => Response::error(req.id, "store_error", e.to_string()),
        (Ok(()), None) => Response::error(req.id, "store_error", "no se creó el milestone"),
    }
}

fn milestone_list(req: Request, state: &State) -> Response {
    let project = match request_project(state, &req.params) {
        Ok(p) => p,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let Ok(conn) = state.reader.lock() else {
        return Response::error(req.id, "store_error", "lector de la base no disponible");
    };
    match symphony_store::deps::milestones_of(&conn, project) {
        Ok(rows) => Response::ok(
            req.id,
            json!({ "milestones": rows.iter().map(milestone_json).collect::<Vec<_>>() }),
        ),
        Err(e) => Response::error(req.id, "store_error", e.to_string()),
    }
}

async fn milestone_assign(req: Request, state: &State) -> Response {
    let task = match resolve_task(state, &req.params, "task") {
        Ok(t) => t,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let milestone: Option<symphony_core::MilestoneId> =
        match req.params.get("milestone").and_then(Value::as_str) {
            Some(m) => match m.parse() {
                Ok(id) => Some(id),
                Err(_) => {
                    return Response::error(req.id, "invalid_params", "`milestone` no es un id");
                }
            },
            None => None,
        };
    let written = state
        .writer
        .write(Box::new(move |t| {
            symphony_store::deps::assign_task(t, task, milestone, now_ms())?;
            Ok(())
        }))
        .await;
    match written {
        Ok(()) => Response::ok(req.id, json!({ "ok": true })),
        Err(e) => Response::error(req.id, "store_error", e.to_string()),
    }
}

async fn milestone_decide(req: Request, state: &State) -> Response {
    let Some(Ok(id)) = req
        .params
        .get("milestone")
        .and_then(Value::as_str)
        .map(str::parse::<symphony_core::MilestoneId>)
    else {
        return Response::error(req.id, "invalid_params", "falta `milestone` (id)");
    };
    let to = match req.params.get("decision").and_then(Value::as_str) {
        Some("approve") => symphony_core::MilestoneStatus::Approved,
        Some("request_changes") => symphony_core::MilestoneStatus::ChangesRequested,
        Some("hold") => symphony_core::MilestoneStatus::Held,
        _ => {
            return Response::error(
                req.id,
                "invalid_params",
                "`decision` tiene que ser approve, request_changes o hold",
            );
        }
    };
    match crate::dependencies::decide_milestone(&state.runtime, id, to).await {
        Ok(()) => Response::ok(req.id, json!({ "status": to.as_str() })),
        Err(e) => Response::error(req.id, "decision_rejected", e),
    }
}

// --- validación (P08.S6) ----------------------------------------------------------------

fn check_json(c: &crate::validation::CheckResult) -> Value {
    json!({
        "command": c.command,
        "name": c.name.as_str(),
        "status": c.status.as_str(),
        "passed": c.passed,
        "failed": c.failed,
        "summary": c.summary,
        "exit_code": c.exit_code,
        "duration_ms": c.duration_ms,
    })
}

/// Valida a pedido del usuario (`USER`): hasta `tier` (por defecto, el gate del proyecto).
async fn validation_run(req: Request, state: &State) -> Response {
    let agent_id = match resolve_agent_id(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    let tier = req
        .params
        .get("tier")
        .and_then(Value::as_u64)
        .and_then(|t| u8::try_from(t).ok())
        .unwrap_or(2);
    match state
        .runtime
        .validate(agent_id, tier, symphony_core::ValidationTrigger::User)
        .await
    {
        Ok(v) => Response::ok(
            req.id,
            json!({
                "passed": v.passed(),
                "tiers": v.tiers.iter().map(|t| json!({
                    "tier": t.tier,
                    "status": t.status.as_str(),
                    "checks": t.checks.iter().map(check_json).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            }),
        ),
        Err(e) => Response::error(req.id, "validation_error", e),
    }
}

fn validation_get(req: Request, state: &State) -> Response {
    agent_view(req, state, |c, agent| {
        let id: symphony_core::AgentId =
            agent.parse().map_err(|_| rusqlite::Error::InvalidQuery)?;
        let runs = symphony_store::validation::runs_of(c, id, 20).map_err(rusqlite::Error::from)?;
        Ok(json!({
            "agent_id": agent,
            "runs": runs.iter().map(|r| json!({
                "id": r.id,
                "tier": r.tier,
                "trigger": r.trigger,
                "status": r.status,
                "started_at": r.started_at,
                "finished_at": r.finished_at,
                "checks": r.checks.iter().map(|k| json!({
                    "name": k.name,
                    "status": k.status,
                    "passed": k.passed,
                    "failed": k.failed,
                    "summary": k.summary,
                    "output_object_id": k.output_object_id,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }))
    })
}

// --- integración, revisión y lotes (P08.S7) ---------------------------------------------

/// La solicitud de integración del request: por `merge_request` o la última del `agent`.
fn mr_of(state: &State, p: &Value) -> Result<String, String> {
    if let Some(id) = p.get("merge_request").and_then(Value::as_str) {
        return Ok(id.to_string());
    }
    let agent = resolve_agent_id(state, p)?;
    let conn = state
        .reader
        .lock()
        .map_err(|_| "lector de la base no disponible".to_string())?;
    symphony_store::merge::latest_mr(&conn, agent)
        .map_err(|e| e.to_string())?
        .map(|m| m.id)
        .ok_or_else(|| {
            "el agente no tiene una solicitud de integración: corre `merge.prepare`".into()
        })
}

async fn merge_prepare(req: Request, state: &State) -> Response {
    let agent = match resolve_agent_id(state, &req.params) {
        Ok(a) => a,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    let validate = req
        .params
        .get("validate")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    match state.runtime.merge_prepare(agent, validate).await {
        Ok(p) => Response::ok(req.id, p.to_json()),
        Err(e) => Response::error(req.id, "merge_error", e),
    }
}

async fn merge_action(req: Request, state: &State) -> Response {
    let id = match mr_of(state, &req.params) {
        Ok(id) => id,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let result = match req.method.as_str() {
        "merge.approve" => state
            .runtime
            .merge_approve(&id)
            .await
            .map(|()| json!({ "merge_request": id, "approved": true })),
        "merge.abort" => state
            .runtime
            .merge_abort(&id)
            .await
            .map(|()| json!({ "merge_request": id, "status": "ABORTED" })),
        "merge.integrate" => state
            .runtime
            .merge_integrate(&id)
            .await
            .map(|commit| json!({ "merge_request": id, "status": "MERGED", "commit": commit })),
        _ => {
            let resolution = match req.params.get("resolution").and_then(Value::as_str) {
                Some("manual") => symphony_core::ConflictResolution::Manual,
                Some("reviewer") => symphony_core::ConflictResolution::Reviewer,
                _ => {
                    return Response::error(
                        req.id,
                        "invalid_params",
                        "`resolution` tiene que ser manual o reviewer",
                    );
                }
            };
            state
                .runtime
                .merge_mark_resolved(&id, resolution)
                .await
                .map(|n| json!({ "merge_request": id, "resolved": n }))
        }
    };
    match result {
        Ok(v) => Response::ok(req.id, v),
        Err(e) => Response::error(req.id, "merge_error", e),
    }
}

fn merge_get(req: Request, state: &State) -> Response {
    agent_view(req, state, |c, agent| {
        let id: symphony_core::AgentId =
            agent.parse().map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mr = symphony_store::merge::latest_mr(c, id).map_err(rusqlite::Error::from)?;
        let (conflicts, preflight) = match &mr {
            Some(m) => (
                symphony_store::merge::conflicts_of(c, &m.id).map_err(rusqlite::Error::from)?,
                m.preflight_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str::<Value>(j).ok()),
            ),
            None => (Vec::new(), None),
        };
        let reviews =
            symphony_store::merge::reviews_of_target(c, id).map_err(rusqlite::Error::from)?;
        Ok(json!({
            "agent_id": agent,
            "merge_request": mr.as_ref().map(|m| json!({
                "id": m.id,
                "status": m.status.as_str(),
                "target_branch": m.target_branch,
                "requires_approval": m.requires_approval,
                "approved_at": m.approved_at,
                "merge_commit": m.merge_commit,
                "merged_at": m.merged_at,
                "preflight": preflight,
            })),
            "conflicts": conflicts.iter().map(|k| json!({
                "path": k.path,
                "other_agent_id": k.other_agent_id.map(|a| a.to_string()),
                "resolution": k.resolution.as_str(),
            })).collect::<Vec<_>>(),
            "reviews": reviews.iter().map(|r| json!({
                "id": r.id,
                "reviewer_agent_id": r.reviewer_agent_id.to_string(),
                "status": r.status.as_str(),
                "recommendation": r.recommendation.map(|x| x.as_str()),
                "findings": r.findings_json.as_deref().and_then(|j| serde_json::from_str::<Value>(j).ok()),
            })).collect::<Vec<_>>(),
        }))
    })
}

/// chat → `main` (P11.5.S6): `prepare` (preflight, sin cambios), `review` (pide la revisión) e
/// `integrate` (merge, solo con `confirm: true`).
async fn chat_merge(req: Request, state: &State) -> Response {
    let root = project_root_param(&req.params);
    let flag = |k: &str, default: bool| {
        req.params
            .get(k)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    };
    let text = |k: &str| {
        req.params
            .get(k)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let runtime = state.runtime.clone();
    let method = req.method.clone();
    let (validate, confirm, skip_review) = (
        flag("validate", false),
        flag("confirm", false),
        flag("skip_review", false),
    );
    let (model, profile) = (text("model"), text("profile"));
    let done = tokio::spawn(async move {
        match method.as_str() {
            "chat.merge.prepare" => runtime
                .chat_merge_prepare(&root, validate)
                .await
                .map(|p| p.to_json()),
            "chat.merge.review" => runtime
                .chat_merge_review(&root, model, profile)
                .await
                .map(|r| json!({ "reviewer_agent_id": r.to_string() })),
            _ => runtime
                .chat_merge_integrate(&root, confirm, skip_review)
                .await
                .map(|c| json!({ "status": "MERGED", "commit": c })),
        }
    })
    .await;
    match done {
        Ok(Ok(v)) => Response::ok(req.id, v),
        Ok(Err(e)) => Response::error(req.id, "merge_error", e),
        Err(e) => Response::error(req.id, "merge_error", e.to_string()),
    }
}

async fn review_start(req: Request, state: &State) -> Response {
    let agent = match resolve_agent_id(state, &req.params) {
        Ok(a) => a,
        Err(e) => return Response::error(req.id, "agent_not_found", e),
    };
    let model = req
        .params
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let profile = req
        .params
        .get("profile")
        .and_then(Value::as_str)
        .map(str::to_string);
    let runtime = state.runtime.clone();
    let started =
        tokio::spawn(async move { runtime.review_start(agent, model, profile).await }).await;
    match started {
        Ok(Ok(reviewer)) => {
            Response::ok(req.id, json!({ "reviewer_agent_id": reviewer.to_string() }))
        }
        Ok(Err(e)) => Response::error(req.id, "review_error", e),
        Err(e) => Response::error(req.id, "review_error", e.to_string()),
    }
}

async fn batch_create(req: Request, state: &State) -> Response {
    let p = &req.params;
    let Some(plan) = p
        .get("plan")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
    else {
        return Response::error(
            req.id,
            "invalid_params",
            "falta `plan` (el plan en Markdown)",
        );
    };
    let title = p
        .get("title")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .map_or_else(|| "Lote".to_string(), |t| t.trim().to_string());
    let project_root = match p.get("project_root").and_then(Value::as_str) {
        Some(r) => PathBuf::from(r),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let execution = if let Some(m) = p.get("model").and_then(Value::as_str) {
        crate::runtime::Execution::Exact(m.to_string())
    } else if let Some(pr) = p.get("profile").and_then(Value::as_str) {
        crate::runtime::Execution::Profile(pr.to_string())
    } else {
        crate::runtime::Execution::DecideLater
    };
    let max_parallel = p
        .get("max_parallel")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok());
    let request = crate::batch::BatchRequest {
        project_root,
        title,
        plan: plan.to_string(),
        execution,
        max_parallel,
        failover: symphony_core::FailoverPolicy::Any,
        context_mode: symphony_core::ContextMode::Balanced,
        delegations: Default::default(),
    };
    let runtime = state.runtime.clone();
    let created = tokio::spawn(async move { runtime.batch_create(request).await }).await;
    match created {
        Ok(Ok(b)) => Response::ok(
            req.id,
            json!({
                "milestone": b.milestone.to_string(),
                "parallel": b.parallel,
                "agents": b.agents.iter().map(|a| json!({
                    "id": a.id,
                    "agent_id": a.agent_id.to_string(),
                    "task_code": a.task_code,
                    "state": a.state.as_str(),
                    "depends_on": a.depends_on,
                })).collect::<Vec<_>>(),
            }),
        ),
        Ok(Err(e)) => Response::error(req.id, "batch_error", e),
        Err(e) => Response::error(req.id, "batch_error", e.to_string()),
    }
}

// --- /orchester (P19.S5) -------------------------------------------------------------

fn project_root_of(p: &Value) -> PathBuf {
    match p.get("project_root").and_then(Value::as_str) {
        Some(r) => PathBuf::from(r),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

fn effort_of(p: &Value) -> Result<Option<crate::delegation::Effort>, String> {
    match p.get("effort").and_then(Value::as_str) {
        None => Ok(None),
        Some(e) => crate::delegation::Effort::parse(e)
            .map(Some)
            .ok_or_else(|| format!("`effort` debe ser barato, producido o razonado (llegó «{e}»)")),
    }
}

/// Crea el planeador que escribe el plan; no ejecuta nada hasta `orchester.launch`.
async fn orchester_plan(req: Request, state: &State) -> Response {
    let p = &req.params;
    let Some(message) = p
        .get("message")
        .and_then(Value::as_str)
        .filter(|m| !m.trim().is_empty())
    else {
        return Response::error(req.id, "invalid_params", "falta `message` (qué orquestar)");
    };
    let (root, message) = (project_root_of(p), message.trim().to_string());
    let profile = p.get("profile").and_then(Value::as_str).map(str::to_string);
    let runtime = state.runtime.clone();
    match tokio::spawn(async move { runtime.orchester_plan(root, message, profile).await }).await {
        Ok(Ok(c)) => Response::ok(
            req.id,
            json!({
                "agent_id": c.agent_id.to_string(),
                "task_code": c.task_code,
                "state": c.state.as_str(),
                "model": c.run.as_ref().map(|(_, m)| m),
            }),
        ),
        Ok(Err(e)) => Response::error(req.id, "orchester_error", e.to_string()),
        Err(e) => Response::error(req.id, "orchester_error", e.to_string()),
    }
}

/// Estado del planeador; con `delegate: true` y el plan listo, también la delegación por tarea.
async fn orchester_status(req: Request, state: &State) -> Response {
    let agent = match resolve_agent_id(state, &req.params) {
        Ok(a) => a,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let effort = match effort_of(&req.params) {
        Ok(e) => e,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let st = match state.runtime.orchester_status(agent) {
        Ok(s) => s,
        Err(e) => return Response::error(req.id, "orchester_error", e),
    };
    let mut out = json!({
        "agent_id": agent.to_string(),
        "state": st.state,
        "reason": st.reason,
        "ready": st.ready,
        "error": st.error,
    });
    if let Some(plan) = &st.plan {
        out["plan"] = json!({
            "title": plan.title,
            "text": st.text,
            "phases": plan.phases.iter().map(|ph| json!({
                "title": ph.title,
                "verify": ph.verify,
                "tasks": ph.tasks.iter().map(|t| json!({
                    "id": t.id,
                    "text": t.text,
                    "needs": t.needs,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        });
    }
    let delegate = req
        .params
        .get("delegate")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if st.ready && delegate {
        match state.runtime.orchester_delegation(agent, effort).await {
            Ok((plan, delegations)) => {
                out["delegations"] = Value::Array(
                    crate::batch::plan_tasks(&plan)
                        .iter()
                        .filter_map(|(id, _)| {
                            delegations
                                .get(id)
                                .map(|d| crate::orchester::delegation_json(id, d))
                        })
                        .collect(),
                );
            }
            Err(e) => return Response::error(req.id, "orchester_error", e),
        }
    }
    Response::ok(req.id, out)
}

/// Lanza el lote del plan aprobado, con la delegación que el usuario vio.
async fn orchester_launch(req: Request, state: &State) -> Response {
    let agent = match resolve_agent_id(state, &req.params) {
        Ok(a) => a,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let p = &req.params;
    let effort = match effort_of(p) {
        Ok(e) => e,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let delegations =
        match crate::orchester::parse_delegations(p.get("delegations").unwrap_or(&Value::Null)) {
            Ok(d) => d,
            Err(e) => return Response::error(req.id, "invalid_params", e),
        };
    let title = p.get("title").and_then(Value::as_str).map(str::to_string);
    let max_parallel = p
        .get("max_parallel")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok());
    let root = project_root_of(p);
    let runtime = state.runtime.clone();
    let launched = tokio::spawn(async move {
        runtime
            .orchester_launch(agent, root, title, delegations, effort, max_parallel)
            .await
    })
    .await;
    match launched {
        Ok(Ok(b)) => Response::ok(
            req.id,
            json!({
                "milestone": b.milestone.to_string(),
                "parallel": b.parallel,
                "agents": b.agents.iter().map(|a| json!({
                    "id": a.id,
                    "agent_id": a.agent_id.to_string(),
                    "task_code": a.task_code,
                    "state": a.state.as_str(),
                    "depends_on": a.depends_on,
                })).collect::<Vec<_>>(),
            }),
        ),
        Ok(Err(e)) => Response::error(req.id, "orchester_error", e),
        Err(e) => Response::error(req.id, "orchester_error", e.to_string()),
    }
}

fn batch_milestone(p: &Value) -> Result<symphony_core::MilestoneId, String> {
    p.get("milestone")
        .and_then(Value::as_str)
        .and_then(|m| m.parse().ok())
        .ok_or_else(|| "falta `milestone` (el id del lote)".to_string())
}

fn batch_status(req: Request, state: &State) -> Response {
    match batch_milestone(&req.params).and_then(|m| state.runtime.batch_status(m)) {
        Ok(v) => Response::ok(req.id, v),
        Err(e) => Response::error(req.id, "batch_error", e),
    }
}

async fn batch_integrate(req: Request, state: &State) -> Response {
    let milestone = match batch_milestone(&req.params) {
        Ok(m) => m,
        Err(e) => return Response::error(req.id, "invalid_params", e),
    };
    let approve = req
        .params
        .get("approve")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    match state.runtime.batch_integrate(milestone, approve).await {
        Ok(v) => Response::ok(req.id, v),
        Err(e) => Response::error(req.id, "batch_error", e),
    }
}

// --- vistas de Fase 2 (P08.S8) -------------------------------------------------------

fn task_list(req: Request, state: &State) -> Response {
    let project = match request_project(state, &req.params) {
        Ok(p) => p.to_string(),
        // Un proyecto sin tareas no es un error para la vista.
        Err(_) => return Response::ok(req.id, json!({ "tasks": [] })),
    };
    read_view(req, state, |c| crate::views::tasks(c, &project))
}

/// System / Resources (18): carga actual, slots pesados y quién espera a quién.
fn system_get(req: Request, state: &State) -> Response {
    let config =
        symphony_core::load_or_create(&symphony_core::SymphonyHome::user_for(&state.home)).ok();
    let perf = config
        .as_ref()
        .map(|c| c.performance.clone())
        .unwrap_or_default();
    let limits = symphony_scheduler::Limits::from_config(&perf);
    let snapshot = state.scheduling.snapshot();
    let sample = state.reader.lock().ok().and_then(|c| {
        c.query_row(
            "SELECT cpu_pct, ram_pct, process_count, sampled_at FROM resource_samples ORDER BY id DESC LIMIT 1",
            [],
            |r| {
                Ok((
                    r.get::<_, f64>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .ok()
    });
    let holder = |h: &symphony_scheduler::Holder| {
        json!({
            "agent": h.agent_label,
            "command": h.command,
            "class": h.class.as_i64(),
        })
    };
    let (running, waiting) = match &snapshot {
        Some(s) => (
            s.running.iter().map(holder).collect::<Vec<_>>(),
            s.waiting
                .iter()
                .map(|(h, why)| {
                    let mut v = holder(h);
                    v["why"] = json!(symphony_scheduler::explain(why));
                    v
                })
                .collect::<Vec<_>>(),
        ),
        None => (Vec::new(), Vec::new()),
    };
    Response::ok(
        req.id,
        json!({
            "profile": perf.profile.as_str(),
            "cpu_pct": sample.map(|s| s.0),
            "ram_pct": sample.map(|s| s.1),
            "process_count": sample.and_then(|s| s.2),
            "sampled_at": sample.map(|s| s.3),
            "heavy_slots_used": running.len(),
            "heavy_slots_total": limits.max_heavy,
            "cpu_ceiling_pct": limits.cpu_ceiling_pct,
            "ram_ceiling_pct": limits.ram_ceiling_pct,
            "running": running,
            "waiting": waiting,
        }),
    )
}

/// Performance Profile (19): cambia `[performance] profile` y lo aplica al scheduler al instante.
async fn performance_set(req: Request, state: &State) -> Response {
    let Some(profile) = req
        .params
        .get("profile")
        .and_then(Value::as_str)
        .map(str::to_ascii_uppercase)
        .filter(|p| matches!(p.as_str(), "ECO" | "BALANCED" | "PERFORMANCE" | "CUSTOM"))
    else {
        return Response::error(
            req.id,
            "invalid_params",
            "`profile` tiene que ser ECO, BALANCED, PERFORMANCE o CUSTOM",
        );
    };
    let home = symphony_core::SymphonyHome::user_for(&state.home);
    match symphony_core::set_value(
        &home,
        "performance.profile",
        toml_edit::Value::from(profile.clone()),
    ) {
        Ok(cfg) => {
            let limits = symphony_scheduler::Limits::from_config(&cfg.performance);
            state.scheduling.set_limits(limits.clone());
            Response::ok(
                req.id,
                json!({
                    "profile": profile,
                    "heavy_slots_total": limits.max_heavy,
                    "cpu_ceiling_pct": limits.cpu_ceiling_pct,
                    "ram_ceiling_pct": limits.ram_ceiling_pct,
                }),
            )
        }
        Err(e) => Response::error(req.id, "config_error", e.to_string()),
    }
}

#[cfg(test)]
mod global_usage_tests {
    use super::global_usage;
    use rusqlite::Connection;

    #[test]
    fn usage_global_reads_registered_databases_without_combining_projects() {
        let home = tempfile::tempdir().unwrap();
        let registry = Connection::open(home.path().join("symphony.db")).unwrap();
        registry
            .execute_batch("CREATE TABLE projects(id TEXT, root_path TEXT, created_at INTEGER);")
            .unwrap();
        for (id, name, tokens) in [("p1", "one", 30), ("p2", "two", 12)] {
            let root = home.path().join(name);
            std::fs::create_dir_all(root.join(".symphony")).unwrap();
            registry
                .execute(
                    "INSERT INTO projects VALUES (?1, ?2, 0)",
                    rusqlite::params![id, root.to_string_lossy()],
                )
                .unwrap();
            let db = Connection::open(root.join(".symphony/symphony.db")).unwrap();
            db.execute_batch("CREATE TABLE usage_records(provider_id TEXT, model_id TEXT, tokens_in INTEGER, tokens_out INTEGER, recorded_at INTEGER);").unwrap();
            db.execute("INSERT INTO usage_records VALUES ('anthropic', 'opus', ?1, 0, CAST(strftime('%s','now') AS INTEGER) * 1000)", [tokens]).unwrap();
        }
        drop(registry);

        let data = global_usage(home.path()).unwrap();
        assert_eq!(data.projects.len(), 2);
        assert_eq!(data.projects[0].providers[0].tokens, 30);
        assert_eq!(data.projects[1].providers[0].tokens, 12);
        assert_eq!(data.projects[0].daily[0].tokens, 30);
        assert_eq!(data.projects[1].daily[0].tokens, 12);
        assert_ne!(data.projects[0].root_path, data.projects[1].root_path);
        assert!(data.incomplete_projects.is_empty());
        assert!(
            !home
                .path()
                .join("one/.symphony/symphony.db-journal")
                .exists()
        );
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;

    #[test]
    fn the_daemon_only_leaves_after_an_unbroken_quiet_stretch() {
        let (t0, limit) = (Instant::now(), Duration::from_secs(600));
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut idle = Idle::default();
        assert!(!idle.expired(true, at(0), limit));
        assert!(!idle.expired(true, at(599), limit));
        // Alguien se conectó: la cuenta vuelve a empezar.
        assert!(!idle.expired(false, at(600), limit));
        assert!(!idle.expired(true, at(700), limit));
        assert!(!idle.expired(true, at(1299), limit));
        assert!(idle.expired(true, at(1300), limit));
    }
}
