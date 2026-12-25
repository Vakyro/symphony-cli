mod client;
mod harness;
mod heavy;
mod hook;
mod mcp;
mod ollama_chat;
mod orchester;
mod quotas;

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use miette::IntoDiagnostic;
use serde_json::{Value, json};
use symphony_core::SymphonyHome;

/// Symphony: coordina tus CLIs de IA para código desde una sola terminal.
#[derive(Parser)]
#[command(name = "symphony", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Estado del daemon (lo arranca si no está vivo).
    Status,
    /// Pasa lo que había antes de P15.5 (una base global) al estado por proyecto.
    Migrate {
        #[command(subcommand)]
        action: MigrateCmd,
    },
    /// Controla el daemon `symphonyd`.
    Daemon {
        #[command(subcommand)]
        action: DaemonCmd,
    },
    /// CLIs de IA detectados (Claude Code, Codex, …).
    Providers {
        #[command(subcommand)]
        action: Option<ProvidersCmd>,
    },
    /// Uso de tokens por proveedor y modelo: lo que informa cada CLI frente a lo que se estima.
    Usage {
        /// Cuántos días hacia atrás (por defecto 7).
        #[arg(long, default_value_t = 7)]
        days: i64,
        /// Consulta las cuotas reales en vivo por proveedor (caché de 60 s).
        #[arg(long)]
        live: bool,
    },
    /// Prepara la carpeta actual como proyecto de Symphony (crea `.symphony/project.toml`).
    Init {
        /// Qué se trabaja aquí: code, document, media o general.
        #[arg(long, default_value = "code")]
        kind: String,
        /// Nombre del proyecto (por defecto, el de la carpeta).
        #[arg(long)]
        name: Option<String>,
        /// Si la carpeta no es un repositorio git, crea uno (los worktrees lo necesitan).
        #[arg(long)]
        git_init: bool,
    },
    /// Conversación suelta, fuera de tus proyectos: abre el chat en `~/.symphony/talk/<nombre>`.
    Talk {
        /// Nombre de la conversación; con el mismo nombre se retoma.
        #[arg(default_value = "general")]
        name: String,
        /// Lista las conversaciones que hay.
        #[arg(long)]
        list: bool,
    },
    /// Crea un agente nuevo con su tarea y workspace aislado.
    Spawn {
        /// Tarea u objetivo del agente.
        task: String,
        /// Modelo canónico exacto (ej. `claude/sonnet`, `codex/gpt-5.x`).
        #[arg(short, long)]
        model: Option<String>,
        /// Profile de modelo (ej. `@code`, `@fast`).
        #[arg(long)]
        profile: Option<String>,
        /// Política de failover (any, same-provider, none).
        #[arg(long, default_value = "any")]
        failover: String,
        /// Modo de contexto (raw, safe, balanced, aggressive).
        #[arg(long, default_value = "balanced")]
        context_mode: String,
        /// Prioridad (número entero).
        #[arg(long, default_value = "0")]
        priority: i64,
        /// Descripción adicional o contexto.
        #[arg(short, long)]
        description: Option<String>,
        /// Directorio raíz del proyecto (default: actual).
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Adjunta una imagen o archivo al prompt (repetible).
        #[arg(long = "attach")]
        attach: Vec<PathBuf>,
    },
    /// Lista los agentes del proyecto.
    Agents {
        /// Incluye agentes completados y cancelados.
        #[arg(short, long)]
        all: bool,
    },
    /// Envía un mensaje o instrucción al executor vivo del agente.
    Send {
        /// ID o número del agente (ej. `1`, `#1`, `01J...`).
        agent: String,
        /// Mensaje a enviar.
        message: String,
        /// Adjunta una imagen o archivo al mensaje (repetible).
        #[arg(long = "attach")]
        attach: Vec<PathBuf>,
    },
    /// Pausa (suspende) el executor de un agente.
    Pause {
        /// ID o número del agente.
        agent: String,
    },
    /// Reanuda un agente pausado.
    Resume {
        /// ID o número del agente.
        agent: String,
    },
    /// Detiene un agente y su executor.
    Stop {
        /// ID o número del agente.
        agent: String,
    },
    /// Termina forzosamente el executor y cancela el agente.
    Kill {
        /// ID o número del agente.
        agent: String,
    },
    /// Cambia el modelo del agente a uno exacto y reinicia el executor.
    Switch {
        /// ID o número del agente.
        agent: String,
        /// Modelo exacto al que cambiar (ej. `claude/sonnet`, `codex/gpt-5.x`).
        #[arg(short, long)]
        model: Option<String>,
        /// Modelo posicional si no se usa `--model`.
        target_model: Option<String>,
        /// En vez de un modelo, un profile (`@code`, `@fast`…): Symphony elige entre los utilizables.
        #[arg(short, long, conflicts_with_all = ["model", "target_model"])]
        profile: Option<String>,
    },
    /// Por qué se eligió el modelo de un agente: decisiones de routing y candidatos evaluados.
    ExplainRoute {
        /// ID o número del agente.
        agent: String,
    },
    /// Context engine: qué entró al último handoff, estadísticas y el original de un objeto.
    Context {
        #[command(subcommand)]
        action: ContextCmd,
    },
    /// Hechos consolidados del proyecto (arquitectura, decisiones, restricciones, convenciones).
    Fact {
        #[command(subcommand)]
        action: FactCmd,
    },
    /// Sugerencias de cambio de modelo (nunca se aplican solas).
    Suggestion {
        #[command(subcommand)]
        action: SuggestionCmd,
    },
    /// Plugins instalados en `~/.symphony/plugins` (validators y context transformers).
    Plugin {
        #[command(subcommand)]
        action: PluginCmd,
    },
    /// Pide a un review agent que revise el trabajo de un agente (solo recomienda; no integra).
    Review {
        /// ID o número del agente a revisar.
        agent: String,
        /// Modelo exacto del revisor (ej. `claude/sonnet`).
        #[arg(long)]
        model: Option<String>,
        /// Profile del revisor (por defecto `@review`).
        #[arg(long, conflicts_with = "model")]
        profile: Option<String>,
    },
    /// Orquesta una tarea grande: un planeador escribe el plan, lo apruebas y se lanza un lote.
    Orchester {
        /// Qué orquestar.
        message: String,
        /// Esfuerzo para todas las tareas: barato, producido o razonado (por defecto, por tarea).
        #[arg(long)]
        effort: Option<String>,
        /// Profile del planeador (por defecto `@best-reasoning`).
        #[arg(long)]
        profile: Option<String>,
        /// Lanza sin pedir confirmación.
        #[arg(short, long)]
        yes: bool,
        /// Agentes simultáneos como máximo.
        #[arg(long)]
        max_parallel: Option<usize>,
    },
    /// El chat general del proyecto (la rama `symphony/chat`).
    Chat {
        #[command(subcommand)]
        action: ChatCmd,
    },
    /// Muestra el git diff del worktree del agente contra su commit base.
    Diff {
        /// ID o número del agente.
        agent: String,
    },
    /// Muestra el historial de mensajes/conversación del agente.
    Logs {
        /// ID o número del agente.
        agent: String,
        /// Cantidad máxima de mensajes a mostrar.
        #[arg(short, long)]
        limit: Option<usize>,
    },
    /// Abre la sesión del agente en el CLI oficial (Claude Code, Codex) en una terminal nueva.
    Attach {
        /// ID o número del agente.
        agent: String,
        /// Solo imprime el comando, sin abrir una terminal.
        #[arg(long)]
        print: bool,
    },
    /// Inspecciona en detalle el estado, tarea, worktree, checkpoints y runs del agente.
    Inspect {
        /// ID o número del agente.
        agent: String,
    },
    /// Skills compartidas entre proveedores (`~/.symphony/skills`, `.symphony/skills`).
    Skills {
        #[command(subcommand)]
        action: Option<ToggleCmd>,
    },
    /// Servidores MCP compartidos (`mcp.toml`) y el broker de contexto.
    Mcp {
        #[command(subcommand)]
        action: McpCmd,
    },
    /// Uso interno: lo ejecutan los hooks de los CLIs.
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        action: HookCmd,
    },
    /// Uso interno: puente HTTP contra Ollama local para `OllamaAdapter` (ADR-0026).
    #[command(hide = true, name = "ollama-chat")]
    OllamaChat {
        /// Modelo de Ollama (ej. `gemma3:1b`).
        #[arg(long)]
        model: String,
        /// Imágenes adjuntas (repetible); se envían en base64 en `messages[].images`.
        #[arg(long = "image")]
        images: Vec<PathBuf>,
        /// Archivo JSON donde se carga y persiste el historial de la conversación.
        #[arg(long)]
        session: Option<PathBuf>,
        /// Dirección loopback de Ollama (por defecto `OLLAMA_HOST` o `http://127.0.0.1:11434`).
        #[arg(long)]
        host: Option<String>,
    },
}

#[derive(Subcommand)]
enum ProvidersCmd {
    /// Vuelve a detectar los CLIs instalados.
    Refresh,
    /// Los modelos de cada proveedor, con el id que acepta `-m`.
    Models,
}

#[derive(Subcommand)]
enum SuggestionCmd {
    /// Las sugerencias pendientes de este proyecto.
    List,
    /// Cambia al modelo sugerido.
    Switch {
        /// Id de la sugerencia (ver `symphony suggestion list`).
        id: String,
    },
    /// Sigue con el modelo actual y descarta la sugerencia.
    Keep {
        /// Id de la sugerencia.
        id: String,
    },
    /// Descarta la sugerencia y no vuelve a sugerir cambios para ese agente.
    Mute {
        /// Id de la sugerencia.
        id: String,
    },
}

#[derive(Subcommand)]
enum PluginCmd {
    /// Lista lo instalado, qué activa este proyecto y lo que no sirve (con el motivo).
    List,
    /// Lanza un plugin y le pide `describe`: comprueba que arranca y que es quien dice ser.
    Check {
        /// Nombre del plugin (la carpeta en `~/.symphony/plugins`).
        name: String,
    },
}

#[derive(Subcommand)]
enum ChatCmd {
    /// Integra el chat en `main`: sin opciones muestra el preflight; `--review` pide la revisión;
    /// `--yes` hace el merge (nunca sin tu confirmación).
    Merge {
        /// Pide a un review agent que revise el chat (solo recomienda).
        #[arg(long, conflicts_with = "yes")]
        review: bool,
        /// Confirma e integra el chat en `main` con un commit de merge.
        #[arg(long)]
        yes: bool,
        /// Con `--yes`: integra aunque el revisor haya fallado o no haya revisión.
        #[arg(long, requires = "yes")]
        skip_review: bool,
        /// Corre la validación del proyecto en el preflight (puede tardar).
        #[arg(long, conflicts_with_all = ["review", "yes"])]
        validate: bool,
        /// Con `--review`: modelo exacto del revisor (ej. `claude/sonnet`).
        #[arg(long, requires = "review")]
        model: Option<String>,
        /// Con `--review`: profile del revisor (por defecto `@review`).
        #[arg(long, requires = "review", conflicts_with = "model")]
        profile: Option<String>,
    },
}

#[derive(Subcommand)]
enum FactCmd {
    /// Registra un hecho vigente (`CURRENT`) sobre el proyecto.
    Set {
        /// Clave única del hecho (ej. `auth_storage`, `db_engine`).
        key: String,
        /// Valor o descripción del hecho.
        value: String,
        /// Tipo de hecho: ARCHITECTURE, DECISION, CONSTRAINT, CONVENTION (default: DECISION).
        #[arg(short, long, default_value = "DECISION")]
        kind: String,
    },
    /// Lista los hechos registrados para el proyecto.
    List {
        /// Incluye hechos reemplazados (SUPERSEDED) y en conflicto (CONFLICT).
        #[arg(short, long)]
        all: bool,
    },
}

#[derive(Subcommand)]
enum ContextCmd {
    /// Qué entró al último handoff de un agente y con qué fidelidad.
    Inspect {
        /// ID o número del agente.
        agent: String,
    },
    /// Compresión, coste de los handoffs y recuperaciones.
    Stats,
    /// El original completo de un objeto de contexto (`ctx://…`).
    Raw {
        /// Dirección `ctx://`.
        uri: String,
    },
}

#[derive(Subcommand)]
enum McpCmd {
    /// Sirve MCP por stdio: `context_search`, `context_retrieve` y `context_lines`.
    Serve,
    /// Lista los servidores de `mcp.toml` (usuario y proyecto) con su estado.
    List,
    /// Enciende un servidor para los agentes nuevos.
    Enable {
        /// Nombre en `mcp.toml`.
        name: String,
    },
    /// Apaga un servidor para los agentes nuevos.
    Disable {
        /// Nombre en `mcp.toml`.
        name: String,
    },
}

#[derive(Subcommand)]
enum ToggleCmd {
    /// Lista las skills encontradas.
    List,
    /// Enciende una skill para los agentes nuevos.
    Enable {
        /// Nombre de la carpeta de la skill.
        name: String,
    },
    /// Apaga una skill para los agentes nuevos.
    Disable {
        /// Nombre de la carpeta de la skill.
        name: String,
    },
}

#[derive(Subcommand)]
enum HookCmd {
    /// Envía al daemon el JSON del hook que llega por stdin.
    Emit,
}

#[derive(Subcommand)]
enum DaemonCmd {
    /// Arranca el daemon si no está corriendo.
    Start,
    /// Detiene el daemon.
    Stop,
    /// Dice si el daemon está corriendo, sin arrancarlo.
    Status,
}

#[derive(Subcommand)]
enum MigrateCmd {
    /// Reparte la base global (`~/.symphony/symphony.db`) en `<proyecto>/.symphony/`. No borra nada.
    Split,
}

/// `symphony migrate split`: apaga el daemon global de antes y le pide a `symphonyd` que reparta
/// la base entre los proyectos que conoce.
fn migrate_split() -> miette::Result<()> {
    let user = SymphonyHome::user().into_diagnostic()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .into_diagnostic()?;
    runtime.block_on(async {
        // El daemon global (el de antes) tiene la base abierta: se apaga para que quede quieta.
        if let Some(mut conn) = client::try_connect(user.root()).await {
            client::call(&mut conn, "shutdown", json!({})).await?;
            drop(conn);
            if !client::wait_stopped(user.root(), Duration::from_secs(10)).await {
                miette::bail!("el daemon global recibió la orden de apagarse pero sigue corriendo");
            }
            println!("daemon global: detenido");
        }
        Ok::<(), miette::Report>(())
    })?;
    let bin = client::daemon_binary()?;
    let status = std::process::Command::new(&bin)
        .arg("migrate-split")
        .arg(user.root())
        .status()
        .into_diagnostic()?;
    if !status.success() {
        miette::bail!("la migración terminó con {status}");
    }
    Ok(())
}

/// `symphony skills|mcp list|enable|disable`: llama al daemon con el proyecto del directorio actual.
async fn shared_command(
    home: &std::path::Path,
    method: &str,
    toggle: Option<(String, bool)>,
    what: &str,
) -> miette::Result<()> {
    let cwd = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .display()
        .to_string();
    let mut conn = client::connect_or_start(home).await?;
    if let Some((name, enabled)) = toggle {
        client::call(
            &mut conn,
            method,
            json!({ "project_root": cwd, "name": name, "enabled": enabled }),
        )
        .await?;
        println!(
            "{what} `{name}` {} (vale para los agentes que se creen o continúen desde ahora)",
            if enabled { "encendido" } else { "apagado" }
        );
        return Ok(());
    }
    let res = client::call(&mut conn, method, json!({ "project_root": cwd })).await?;
    print_shared(&res);
    Ok(())
}

fn print_shared(res: &Value) {
    let on = |v: &Value| {
        if v["enabled"].as_bool() == Some(true) {
            "on "
        } else {
            "off"
        }
    };
    if let Some(skills) = res["skills"].as_array() {
        if skills.is_empty() {
            println!(
                "no hay skills compartidas: crea `~/.symphony/skills/<nombre>/SKILL.md` o `.symphony/skills/<nombre>/SKILL.md`"
            );
        }
        for s in skills {
            let extra = if s["shadowed"].as_bool() == Some(true) {
                " (tapada por la del proyecto)"
            } else {
                ""
            };
            println!(
                "{} {:<24} {:<8} {}{extra}",
                on(s),
                s["name"].as_str().unwrap_or(""),
                s["scope"].as_str().unwrap_or(""),
                s["description"].as_str().unwrap_or("")
            );
        }
    }
    if let Some(servers) = res["servers"].as_array() {
        if servers.is_empty() {
            println!(
                "no hay servidores MCP: define `[servers.<nombre>]` en `~/.symphony/mcp.toml` o `.symphony/mcp.toml`"
            );
        }
        for s in servers {
            let target = s["command"]
                .as_str()
                .or_else(|| s["url"].as_str())
                .unwrap_or("");
            let note = s["note"]
                .as_str()
                .map(|n| format!(" — {n}"))
                .unwrap_or_default();
            println!(
                "{} {:<24} {:<8} {:<6} {target}{note}",
                on(s),
                s["name"].as_str().unwrap_or(""),
                s["scope"].as_str().unwrap_or(""),
                s["transport"].as_str().unwrap_or("")
            );
        }
        for w in res["warnings"].as_array().into_iter().flatten() {
            eprintln!("aviso: {}", w.as_str().unwrap_or(""));
        }
    }
}

/// El nombre es una carpeta: nada de rutas ni nombres que Windows no acepta.
fn talk_name(name: &str) -> miette::Result<&str> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(name)
    } else {
        Err(miette::miette!(
            "«{name}» no sirve de nombre: usa letras, números, `-` y `_` (hasta 40)"
        ))
    }
}

fn talks(base: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn main() -> miette::Result<()> {
    // Enlazado como `cargo`, `npm`…: no es `symphony`, es ese programa con turno.
    if let Some(name) = heavy::shim_name() {
        std::process::exit(heavy::run_shim(&name));
    }
    let cli = Cli::parse();
    // Antes que nada: un hook nunca puede fallar por el home, el runtime o el daemon.
    if let Some(Cmd::Hook {
        action: HookCmd::Emit,
    }) = cli.command
    {
        hook::emit();
        return Ok(());
    }
    // La migración mira el home del usuario, no un proyecto: no necesita estar dentro de uno.
    if let Some(Cmd::Migrate {
        action: MigrateCmd::Split,
    }) = cli.command
    {
        return migrate_split();
    }
    // El puente de Ollama habla directo con loopback por TcpStream: sin runtime async ni proyecto.
    if let Some(Cmd::OllamaChat {
        model,
        images,
        session,
        host,
    }) = cli.command
    {
        return ollama_chat::run(ollama_chat::Options {
            model,
            images,
            session,
            host,
        });
    }
    let talk = matches!(cli.command, Some(Cmd::Talk { .. }));
    if let Some(Cmd::Talk { name, list }) = &cli.command {
        let base = SymphonyHome::user().into_diagnostic()?.root().join("talk");
        if *list {
            for name in talks(&base) {
                println!("{name}");
            }
            return Ok(());
        }
        let dir = base.join(talk_name(name)?);
        std::fs::create_dir_all(&dir).into_diagnostic()?;
        std::env::set_current_dir(&dir).into_diagnostic()?;
    }
    let home = if talk {
        // Siempre la suya, aunque `SYMPHONY_HOME` apunte a otro proyecto.
        SymphonyHome::at(std::env::current_dir().into_diagnostic()?.join(".symphony"))
    } else {
        SymphonyHome::resolve().into_diagnostic()?
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .into_diagnostic()?;
    runtime.block_on(run(cli, home))
}

async fn run(cli: Cli, home: SymphonyHome) -> miette::Result<()> {
    let home = home.root();
    let talk = matches!(cli.command, Some(Cmd::Talk { .. }));
    match cli.command {
        // Ya atendidas en `main`, antes de buscar el proyecto.
        Some(Cmd::Migrate { .. } | Cmd::OllamaChat { .. }) => {}
        None | Some(Cmd::Talk { .. }) => {
            use std::io::IsTerminal;
            if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
                println!(
                    "`symphony` sin argumentos abre la TUI y necesita una terminal interactiva."
                );
                println!("Sin terminal: `symphony status`, `symphony agents` o `symphony --help`.");
                return Ok(());
            }
            let cwd = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .display()
                .to_string();
            let mut requests = client::connect_or_start(home).await?;
            if talk && !home.join("project.toml").is_file() {
                client::call(
                    &mut requests,
                    "project.init",
                    json!({ "project_root": cwd, "kind": "general", "git_init": true }),
                )
                .await?;
            }
            let events = client::connect_or_start(home).await?;
            symphony_tui::run(requests, events, cwd)
                .await
                .into_diagnostic()?;
        }
        Some(Cmd::Hook {
            action: HookCmd::Emit,
        }) => hook::emit(),
        Some(Cmd::Mcp {
            action: McpCmd::Serve,
        }) => mcp::serve(home.to_path_buf()).await?,
        Some(Cmd::Mcp { action }) => {
            let (method, toggle) = match action {
                McpCmd::List | McpCmd::Serve => ("mcp.list", None),
                McpCmd::Enable { name } => ("mcp.set_enabled", Some((name, true))),
                McpCmd::Disable { name } => ("mcp.set_enabled", Some((name, false))),
            };
            shared_command(home, method, toggle, "servidor").await?;
        }
        Some(Cmd::Skills { action }) => {
            let (method, toggle) = match action {
                None | Some(ToggleCmd::List) => ("skills.shared", None),
                Some(ToggleCmd::Enable { name }) => ("skills.set_enabled", Some((name, true))),
                Some(ToggleCmd::Disable { name }) => ("skills.set_enabled", Some((name, false))),
            };
            shared_command(home, method, toggle, "skill").await?;
        }
        Some(Cmd::Providers {
            action: Some(ProvidersCmd::Models),
        }) => {
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(&mut conn, "models.list", json!({})).await?;
            let all = res["models"].as_array().into_iter().flatten();
            for m in all.filter(|m| m["available"].as_bool().unwrap_or(true)) {
                println!(
                    "{:<48} {}",
                    m["id"].as_str().unwrap_or(""),
                    m["display_name"].as_str().unwrap_or("")
                );
            }
        }
        Some(Cmd::Providers { action }) => {
            let method = if matches!(action, Some(ProvidersCmd::Refresh)) {
                "providers.refresh"
            } else {
                "providers.list"
            };
            let mut conn = client::connect_or_start(home).await?;
            print_providers(&client::call(&mut conn, method, json!({ "live": true })).await?);
        }
        Some(Cmd::Usage { days, live }) => {
            let mut conn = client::connect_or_start(home).await?;
            if live {
                let res = client::call(&mut conn, "usage.live", json!({})).await?;
                print!("{}", quotas::format_live_usage(&res));
            } else {
                print_usage(&client::call(&mut conn, "usage.get", json!({ "days": days })).await?);
            }
        }
        Some(Cmd::Status) => {
            let mut conn = client::connect_or_start(home).await?;
            print_status(&client::call(&mut conn, "status", json!({})).await?);
        }
        Some(Cmd::Init {
            kind,
            name,
            git_init,
        }) => {
            let cwd = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .display()
                .to_string();
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(
                &mut conn,
                "project.init",
                json!({ "project_root": cwd, "kind": kind, "name": name, "git_init": git_init }),
            )
            .await?;
            println!(
                "proyecto \"{}\" ({}) listo en {}",
                res["name"].as_str().unwrap_or(""),
                res["kind"].as_str().unwrap_or(""),
                res["root"].as_str().unwrap_or("")
            );
            println!("creado: .symphony/project.toml");
            println!("creado: .symphony/.gitignore (incluye brain/)");
            println!("configurado: harness Flintstone, animaciones activas, compact cada 3 tareas");
        }
        Some(Cmd::Spawn {
            task,
            model,
            profile,
            failover,
            context_mode,
            priority,
            description,
            cwd,
            attach,
        }) => {
            let cwd_str = cwd
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
                .display()
                .to_string();
            let mut params = json!({
                "title": task,
                "description": description,
                "project_root": cwd_str,
                "model": model,
                "profile": profile,
                "failover": db_value(&failover),
                "context_mode": db_value(&context_mode),
                "priority": priority,
            });
            if !attach.is_empty() {
                params["attachments"] = json!(resolve_attachments(&attach));
            }
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(&mut conn, "agent.create", params).await?;
            print_spawn(&res);
        }
        Some(Cmd::Agents { all }) => {
            let cwd_str = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .display()
                .to_string();
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(
                &mut conn,
                "agent.list",
                json!({ "project_root": cwd_str, "all": all }),
            )
            .await?;
            print_agents(&res);
        }
        Some(Cmd::Send {
            agent,
            message,
            attach,
        }) => {
            let mut params = json!({ "agent": agent, "text": message });
            if !attach.is_empty() {
                params["attachments"] = json!(resolve_attachments(&attach));
            }
            let mut conn = client::connect_or_start(home).await?;
            let _ = client::call(&mut conn, "agent.send", params).await?;
            println!("mensaje enviado al agente {agent}");
        }
        Some(Cmd::Pause { agent }) => {
            let mut conn = client::connect_or_start(home).await?;
            let _ = client::call(&mut conn, "agent.pause", json!({ "agent": agent })).await?;
            println!("agente {agent} pausado");
        }
        Some(Cmd::Resume { agent }) => {
            let mut conn = client::connect_or_start(home).await?;
            let _ = client::call(&mut conn, "agent.resume", json!({ "agent": agent })).await?;
            println!("agente {agent} reanudado");
        }
        Some(Cmd::Stop { agent }) => {
            let mut conn = client::connect_or_start(home).await?;
            // La rama se lee antes: al detenerse el agente se retira (worktree y memoria fuera).
            let branch = client::call(&mut conn, "agent.inspect", json!({ "agent": agent }))
                .await
                .ok()
                .and_then(|r| r["worktree"]["branch"].as_str().map(str::to_string));
            let _ = client::call(&mut conn, "agent.stop", json!({ "agent": agent })).await?;
            println!("agente {agent} detenido");
            if let Some(b) = branch {
                println!(
                    "  su trabajo queda en la rama {b} (git merge {b}); resumen en .symphony/SYMPHONY.md"
                );
            }
        }
        Some(Cmd::Kill { agent }) => {
            let mut conn = client::connect_or_start(home).await?;
            let _ = client::call(&mut conn, "agent.kill", json!({ "agent": agent })).await?;
            println!("agente {agent} terminado");
        }
        Some(Cmd::Switch {
            agent,
            model,
            target_model,
            profile,
        }) => {
            let mut conn = client::connect_or_start(home).await?;
            let (params, target) = match (&profile, model.or(target_model)) {
                (Some(p), _) => (json!({ "agent": agent, "profile": p }), p.clone()),
                (None, Some(m)) => (json!({ "agent": agent, "model": m }), m),
                (None, None) => {
                    return Err(miette::miette!(
                        "falta especificar el modelo (ej. `claude/sonnet`) o un `--profile`"
                    ));
                }
            };
            let res = client::call(&mut conn, "agent.switch", params).await?;
            println!(
                "agente {agent} cambiado a {} (run {})",
                res["model"].as_str().unwrap_or(&target),
                res["run_id"].as_str().unwrap_or("?")
            );
        }
        Some(Cmd::ExplainRoute { agent }) => {
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(&mut conn, "route.explain", json!({ "agent": agent })).await?;
            print_route(&res);
        }
        Some(Cmd::Context { action }) => {
            let mut conn = client::connect_or_start(home).await?;
            match action {
                ContextCmd::Inspect { agent } => {
                    let res = client::call(&mut conn, "context.inspect", json!({ "agent": agent }))
                        .await?;
                    print_context_inspect(&res);
                }
                ContextCmd::Stats => {
                    let res = client::call(&mut conn, "context.stats", json!({})).await?;
                    print_context_stats(&res);
                }
                ContextCmd::Raw { uri } => {
                    let cwd = std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .display()
                        .to_string();
                    let res = client::call(
                        &mut conn,
                        "context.raw",
                        json!({ "uri": uri, "project_root": cwd }),
                    )
                    .await?;
                    print!("{}", res["text"].as_str().unwrap_or(""));
                }
            }
        }
        Some(Cmd::Chat {
            action:
                ChatCmd::Merge {
                    review,
                    yes,
                    skip_review,
                    validate,
                    model,
                    profile,
                },
        }) => {
            let cwd = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .display()
                .to_string();
            let mut conn = client::connect_or_start(home).await?;
            if yes {
                let res = client::call(
                    &mut conn,
                    "chat.merge.integrate",
                    json!({ "project_root": cwd, "confirm": true, "skip_review": skip_review }),
                )
                .await?;
                println!(
                    "Chat integrado en la rama principal: {}",
                    res["commit"].as_str().unwrap_or("?")
                );
            } else if review {
                let res = client::call(
                    &mut conn,
                    "chat.merge.review",
                    json!({ "project_root": cwd, "model": model, "profile": profile }),
                )
                .await?;
                println!(
                    "Revisión pedida al agente {}. Cuando termine, corre `symphony chat merge` para ver su veredicto.",
                    res["reviewer_agent_id"].as_str().unwrap_or("?")
                );
            } else {
                let res = client::call(
                    &mut conn,
                    "chat.merge.prepare",
                    json!({ "project_root": cwd, "validate": validate }),
                )
                .await?;
                print_chat_merge(&res);
            }
        }
        Some(Cmd::Suggestion { action }) => {
            let mut conn = client::connect_or_start(home).await?;
            let (id, verb) = match action {
                SuggestionCmd::List => {
                    let cwd = std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .display()
                        .to_string();
                    let res =
                        client::call(&mut conn, "suggestion.list", json!({ "project_root": cwd }))
                            .await?;
                    let empty = Vec::new();
                    let rows = res["suggestions"].as_array().unwrap_or(&empty);
                    if rows.is_empty() {
                        println!("No hay sugerencias pendientes.");
                    }
                    for s in rows {
                        println!(
                            "{}  {} → {}  ({:.0} %)\n    {}",
                            s["id"].as_str().unwrap_or("?"),
                            s["current_model_id"].as_str().unwrap_or("?"),
                            s["suggested_model_id"].as_str().unwrap_or("?"),
                            s["confidence"].as_f64().unwrap_or(0.0) * 100.0,
                            s["reason"].as_str().unwrap_or("")
                        );
                    }
                    return Ok(());
                }
                SuggestionCmd::Switch { id } => (id, "switch"),
                SuggestionCmd::Keep { id } => (id, "keep"),
                SuggestionCmd::Mute { id } => (id, "mute"),
            };
            let res = client::call(
                &mut conn,
                "suggestion.resolve",
                json!({ "id": id, "action": verb }),
            )
            .await?;
            println!(
                "Sugerencia {}: {}",
                id,
                res["status"].as_str().unwrap_or("?")
            );
        }
        Some(Cmd::Plugin { action }) => {
            let mut conn = client::connect_or_start(home).await?;
            match action {
                PluginCmd::List => {
                    let cwd = std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .display()
                        .to_string();
                    let res =
                        client::call(&mut conn, "plugin.list", json!({ "project_root": cwd }))
                            .await?;
                    print_plugins(&res);
                }
                PluginCmd::Check { name } => {
                    let res =
                        client::call(&mut conn, "plugin.check", json!({ "name": name })).await?;
                    if res["ok"].as_bool().unwrap_or(false) {
                        println!(
                            "✓ {} responde (tipo {}, plugin_api {}, {} ms)",
                            res["name"].as_str().unwrap_or("?"),
                            res["kind"].as_str().unwrap_or("?"),
                            res["plugin_api"],
                            res["elapsed_ms"]
                        );
                    } else {
                        println!(
                            "✗ {}: {}",
                            res["name"].as_str().unwrap_or("?"),
                            res["error"].as_str().unwrap_or("falló")
                        );
                        std::process::exit(1);
                    }
                }
            }
        }
        Some(Cmd::Review {
            agent,
            model,
            profile,
        }) => {
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(
                &mut conn,
                "review.start",
                json!({ "agent": agent, "model": model, "profile": profile }),
            )
            .await?;
            println!(
                "Revisión pedida al agente {}. Su veredicto queda guardado al terminar \
                 (aparece en la vista del agente y en `symphony chat merge`).",
                res["reviewer_agent_id"].as_str().unwrap_or("?")
            );
        }
        Some(Cmd::Orchester {
            message,
            effort,
            profile,
            yes,
            max_parallel,
        }) => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            orchester::run(
                home,
                cwd,
                orchester::Options {
                    message,
                    effort,
                    profile,
                    yes,
                    max_parallel,
                },
            )
            .await?;
        }
        Some(Cmd::Fact { action }) => {
            let cwd_str = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .display()
                .to_string();
            let mut conn = client::connect_or_start(home).await?;
            match action {
                FactCmd::Set { key, value, kind } => {
                    let res = client::call(
                        &mut conn,
                        "fact.set",
                        json!({
                            "project_root": cwd_str,
                            "key": key,
                            "value": value,
                            "kind": kind,
                        }),
                    )
                    .await?;
                    println!(
                        "hecho registrado: [{}] {} = {} ({})",
                        res["kind"].as_str().unwrap_or(""),
                        res["key"].as_str().unwrap_or(""),
                        res["value"].as_str().unwrap_or(""),
                        res["status"].as_str().unwrap_or("CURRENT")
                    );
                }
                FactCmd::List { all } => {
                    let res = client::call(
                        &mut conn,
                        "fact.list",
                        json!({
                            "project_root": cwd_str,
                            "all": all,
                        }),
                    )
                    .await?;
                    print_facts(&res);
                }
            }
        }
        Some(Cmd::Diff { agent }) => {
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(&mut conn, "agent.diff", json!({ "agent": agent })).await?;
            let diff = res["diff"].as_str().unwrap_or("");
            if diff.trim().is_empty() {
                println!("Sin cambios sin commitear.");
            } else {
                print!("{diff}");
                if !diff.ends_with('\n') {
                    println!();
                }
            }
        }
        Some(Cmd::Logs { agent, limit }) => {
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(
                &mut conn,
                "agent.logs",
                json!({ "agent": agent, "limit": limit }),
            )
            .await?;
            let empty = Vec::new();
            let messages = res["messages"].as_array().unwrap_or(&empty);
            if messages.is_empty() {
                println!("Sin mensajes.");
            } else {
                for m in messages {
                    let role = m["role"].as_str().unwrap_or("MSG");
                    let content = m["content"].as_str().unwrap_or("");
                    println!("[{role}] {content}");
                }
            }
        }
        Some(Cmd::Attach { agent, print }) => {
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(
                &mut conn,
                "agent.attach",
                json!({ "agent": agent, "open": !print }),
            )
            .await?;
            let command = res["command"].as_str().unwrap_or("");
            if print {
                println!("{command}");
            } else if res["opened"].as_bool().unwrap_or(false) {
                println!(
                    "sesión del agente {agent} abierta en {} (terminal nueva)",
                    res["cli"].as_str().unwrap_or("el CLI")
                );
            } else {
                println!(
                    "no se pudo abrir una terminal ({}); córrelo a mano:",
                    res["error"].as_str().unwrap_or("?")
                );
                println!("  {command}");
            }
        }
        Some(Cmd::Inspect { agent }) => {
            let mut conn = client::connect_or_start(home).await?;
            let res = client::call(&mut conn, "agent.inspect", json!({ "agent": agent })).await?;
            print_inspect(&res);
        }
        Some(Cmd::Daemon {
            action: DaemonCmd::Status,
        }) => {
            let status = match client::try_connect(home).await {
                Some(mut conn) => client::call(&mut conn, "status", json!({})).await.map(Some),
                None => Ok(None),
            };
            match status {
                Ok(Some(s)) => print_status(&s),
                Ok(None) => println!("daemon: detenido"),
                // Murió justo mientras preguntábamos: si soltó el lock, está detenido.
                Err(e)
                    if e.is_connection_lost()
                        && !symphony_protocol::transport::daemon_lock_held(home) =>
                {
                    println!("daemon: detenido")
                }
                Err(e) => return Err(e.into()),
            }
        }
        Some(Cmd::Daemon {
            action: DaemonCmd::Start,
        }) => match client::ensure_running(home).await? {
            client::Ensured::Running(mut conn) => {
                let status = client::call(&mut conn, "status", json!({})).await?;
                println!("daemon: ya estaba corriendo (pid {})", status["pid"]);
            }
            client::Ensured::Started(pid, _) => println!("daemon: iniciado (pid {pid})"),
        },
        Some(Cmd::Daemon {
            action: DaemonCmd::Stop,
        }) => match client::try_connect(home).await {
            None => println!("daemon: no estaba corriendo"),
            Some(mut conn) => {
                client::call(&mut conn, "shutdown", json!({})).await?;
                drop(conn);
                if !client::wait_stopped(home, Duration::from_secs(10)).await {
                    miette::bail!("el daemon recibió la orden de apagarse pero sigue corriendo");
                }
                println!("daemon: detenido");
            }
        },
    }
    Ok(())
}

fn print_spawn(res: &Value) {
    println!("agente {} creado", res["name"].as_str().unwrap_or(""));
    println!("  tarea:    {}", res["task_code"].as_str().unwrap_or(""));
    println!("  worktree: {}", res["worktree"].as_str().unwrap_or(""));
    println!("  rama:     {}", res["branch"].as_str().unwrap_or(""));
    if let Some(run) = res.get("run").and_then(Value::as_object) {
        println!(
            "  estado:   {} ({})",
            res["state"].as_str().unwrap_or(""),
            run["model"].as_str().unwrap_or("")
        );
    } else {
        println!("  estado:   {}", res["state"].as_str().unwrap_or(""));
    }
}

fn print_agents(res: &Value) {
    let empty = Vec::new();
    let rows = res["agents"].as_array().unwrap_or(&empty);
    if rows.is_empty() {
        println!("No hay agentes activos.");
        return;
    }
    println!("{:<16} {:<15} {:<20} TAREA", "AGENTE", "ESTADO", "MODELO");
    for a in rows {
        let name = a["name"].as_str().unwrap_or("—");
        let state = a["state"].as_str().unwrap_or("—");
        let model = a["model_id"].as_str().unwrap_or("—");
        let task = a["task_title"].as_str().unwrap_or("—");
        println!("{:<16} {:<15} {:<20} {}", name, state, model, task);
    }
}

fn print_inspect(res: &Value) {
    let a = &res["agent"];
    let t = &res["task"];
    let w = &res["worktree"];
    let r = &res["current_run"];
    let c = &res["latest_checkpoint"];
    println!(
        "AGENTE {}: {}",
        a["name"].as_str().unwrap_or(""),
        a["id"].as_str().unwrap_or("")
    );
    let reason = a["state_reason"]
        .as_str()
        .map(|r| format!(" ({r})"))
        .unwrap_or_default();
    println!(
        "  estado:     {}{}",
        a["state"].as_str().unwrap_or(""),
        reason
    );
    println!(
        "  tarea:      {} · {}",
        t["code"].as_str().unwrap_or(""),
        t["title"].as_str().unwrap_or("")
    );
    if let Some(desc) = t["description"].as_str() {
        println!("  detalle:    {desc}");
    }
    if let Some(m) = r["model_id"].as_str() {
        println!("  modelo:     {m} (run #{})", r["seq"]);
    } else if let Some(req_m) = a["requested_model_id"].as_str() {
        println!("  modelo req: {req_m}");
    }
    if w.is_object() {
        println!(
            "  worktree:   {} (rama {})",
            w["path"].as_str().unwrap_or(""),
            w["branch"].as_str().unwrap_or("")
        );
    }
    println!(
        "  failover:   {}",
        a["failover_policy"].as_str().unwrap_or("")
    );
    println!("  contexto:   {}", a["context_mode"].as_str().unwrap_or(""));
    if c.is_object() {
        println!(
            "  checkpoint: #{} (commit {})",
            c["seq"],
            c["head_commit"].as_str().unwrap_or("—")
        );
        if let Some(next) = c["next_step"].as_str() {
            println!("  siguiente:  {next}");
        }
    }
}

fn print_status(status: &Value) {
    let uptime_s = status["uptime_ms"].as_u64().unwrap_or(0) / 1000;
    println!("daemon: corriendo");
    println!("  pid:      {}", status["pid"]);
    println!("  versión:  {}", status["version"].as_str().unwrap_or("?"));
    println!("  activo:   {}", human_duration(uptime_s));
    println!("  home:     {}", status["home"].as_str().unwrap_or("?"));
}

/// Cuota con su certeza: nunca un porcentaje que el CLI no informó (FLOW §12.3).
fn quota_label(health: &Value) -> String {
    match health["certainty"].as_str() {
        Some("KNOWN") => health["remaining"]
            .as_f64()
            .map_or("desconocida".into(), |r| {
                format!("{:.0} % restante", r * 100.0)
            }),
        Some("ESTIMATED") => "estimada".into(),
        _ => "desconocida".into(),
    }
}

fn print_providers(v: &Value) {
    let empty = Vec::new();
    let rows = v["providers"].as_array().unwrap_or(&empty);
    if rows.is_empty() {
        println!("No hay proveedores registrados.");
        return;
    }
    let cells: Vec<String> = rows
        .iter()
        .map(|p| quotas::provider_quota_cell(p, &quota_label(&p["health"])))
        .collect();
    let quota_width = cells
        .iter()
        .map(|c| c.chars().count())
        .max()
        .unwrap_or(14)
        .max(14);
    println!(
        "{:<10} {:<10} {:<13} {:<quota_width$} {:<10} {:>7}  RUTA",
        "PROVEEDOR", "ESTADO", "SALUD", "CUOTA", "VERSIÓN", "MODELOS"
    );
    for (p, quota_col) in rows.iter().zip(cells.iter()) {
        let text = |k: &str| p[k].as_str().unwrap_or("—").to_string();
        println!(
            "{:<10} {:<10} {:<13} {:<quota_width$} {:<10} {:>7}  {}",
            text("display_name"),
            text("setup_state"),
            p["health"]["state"].as_str().unwrap_or("UNKNOWN"),
            quota_col,
            text("cli_version"),
            p["models"],
            text("cli_path")
        );
    }
}

fn print_plugins(v: &Value) {
    let empty = Vec::new();
    let plugins = v["plugins"].as_array().unwrap_or(&empty);
    if plugins.is_empty() {
        println!(
            "No hay plugins instalados en {}.",
            v["installed_dir"].as_str().unwrap_or("~/.symphony/plugins")
        );
    } else {
        println!(
            "{:<26} {:<20} {:<9} {:<8} DESCRIPCIÓN",
            "PLUGIN", "TIPO", "VERSIÓN", "ACTIVO"
        );
        for p in plugins {
            let note = if p["supported"].as_bool().unwrap_or(true) {
                ""
            } else {
                " (tipo no soportado todavía)"
            };
            println!(
                "{:<26} {:<20} {:<9} {:<8} {}{note}",
                p["name"].as_str().unwrap_or("?"),
                p["kind"].as_str().unwrap_or("?"),
                p["version"].as_str().unwrap_or("?"),
                if p["enabled"].as_bool().unwrap_or(false) {
                    "sí"
                } else {
                    "no"
                },
                p["description"].as_str().unwrap_or("")
            );
        }
    }
    for p in v["problems"].as_array().unwrap_or(&empty) {
        println!(
            "✗ {}: {}",
            p["dir"].as_str().unwrap_or("?"),
            p["problem"].as_str().unwrap_or("?")
        );
    }
    for n in v["enabled_but_missing"].as_array().unwrap_or(&empty) {
        println!(
            "! `{}` está activado en project.toml pero no está instalado",
            n.as_str().unwrap_or("?")
        );
    }
}

fn print_chat_merge(v: &Value) {
    println!(
        "Integrar `{}` en `{}` — {} commit(s) por integrar
",
        v["source"].as_str().unwrap_or("?"),
        v["target"].as_str().unwrap_or("?"),
        v["ahead"].as_u64().unwrap_or(0)
    );
    let empty = Vec::new();
    for c in v["checks"].as_array().unwrap_or(&empty) {
        let mark = match c["status"].as_str().unwrap_or("") {
            "PASS" => "✓",
            "WARN" => "!",
            _ => "✗",
        };
        println!(
            "  {mark} {:<17} {}",
            c["name"].as_str().unwrap_or("?"),
            c["detail"].as_str().unwrap_or("")
        );
    }
    println!();
    if v["ready"].as_bool().unwrap_or(false) {
        println!(
            "Listo. Pide la revisión con `symphony chat merge --review` e integra con `symphony chat merge --yes`."
        );
    } else {
        println!("Hay comprobaciones en ✗: corrígelas y vuelve a correr `symphony chat merge`.");
    }
}

fn print_route(v: &Value) {
    let empty = Vec::new();
    let decisions = v["decisions"].as_array().unwrap_or(&empty);
    let Some(d) = decisions.first() else {
        println!("Este agente todavía no tiene decisiones de routing registradas.");
        return;
    };
    println!(
        "Decisión más reciente: {} · {}\n",
        d["trigger"].as_str().unwrap_or("?"),
        d["profile"].as_str().unwrap_or("modelo exacto")
    );
    println!("{}\n", d["explanation"].as_str().unwrap_or(""));
    println!("{:<30} {:<11} {:>7}  MOTIVO", "MODELO", "ESTADO", "PUNTAJE");
    for c in d["candidates"].as_array().unwrap_or(&empty) {
        let eligible = c["eligible"].as_bool().unwrap_or(false);
        println!(
            "{:<30} {:<11} {:>7}  {}",
            c["model_id"].as_str().unwrap_or("?"),
            if eligible { "elegible" } else { "descartado" },
            c["score"]
                .as_f64()
                .map_or("—".into(), |s| format!("{s:.2}")),
            c["reject_reason"].as_str().unwrap_or("")
        );
    }
    if decisions.len() > 1 {
        println!("\nDecisiones anteriores:");
        for p in &decisions[1..] {
            println!(
                "  {} → {}",
                p["trigger"].as_str().unwrap_or("?"),
                p["selected"].as_str().unwrap_or("ninguno")
            );
        }
    }
}

fn print_context_inspect(v: &Value) {
    let h = &v["handoff"];
    if h.is_null() {
        println!("El agente no tiene handoffs.");
        return;
    }
    println!(
        "Handoff {} · modo {} · {} tokens enviados de {} en RAW · {} ms",
        h["id"].as_str().unwrap_or("?"),
        h["mode"].as_str().unwrap_or("?"),
        h["tokens_sent"],
        h["tokens_raw_estimate"],
        h["build_ms"]
    );
    let items = v["items"].as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        println!("(primer arranque: solo el objetivo, sin detalle por sección)");
        return;
    }
    println!(
        "{:<11} {:<10} {:>8}  ORIGEN",
        "SECCIÓN", "FIDELIDAD", "TOKENS"
    );
    for i in items {
        let fidelity = match i["fidelity"].as_i64() {
            Some(5) => "completo",
            Some(4) => "recortado",
            Some(3) => "resumen",
            Some(2) => "esqueleto",
            Some(1) => "referencia",
            Some(0) => "omitido",
            _ => "?",
        };
        println!(
            "{:<11} {:<10} {:>8}  {}",
            i["section"].as_str().unwrap_or("?"),
            fidelity,
            i["tokens"],
            i["path"].as_str().unwrap_or("")
        );
    }
}

fn print_context_stats(v: &Value) {
    println!(
        "{} objetos de contexto, {} chunks buscables.",
        v["objects"], v["chunks"]
    );
    let empty = Vec::new();
    let comp = v["compression"].as_array().unwrap_or(&empty);
    if comp.is_empty() {
        println!("Sin objetos comprimidos todavía.");
    }
    for c in comp {
        println!(
            "  {:<13} {:>5} objetos · {} → {} tokens",
            c["compressor"].as_str().unwrap_or("?"),
            c["objects"],
            c["tokens_original"],
            c["tokens_compressed"]
        );
    }
    for h in v["handoffs"].as_array().unwrap_or(&empty) {
        println!(
            "  handoffs {:<10} {:>4} · {} tokens enviados de {} en RAW · {} necesitaron recuperar · {} no continuaron",
            h["mode"].as_str().unwrap_or("?"),
            h["handoffs"],
            h["tokens_sent"],
            h["tokens_raw"],
            h["needed_retrieval"],
            h["failed_to_continue"]
        );
    }
    let r = &v["retrievals"];
    println!(
        "  recuperaciones: {} ({} sin resultado) · {} tokens devueltos",
        r["total"], r["misses"], r["tokens_returned"]
    );
}

fn print_facts(res: &Value) {
    let empty = Vec::new();
    let rows = res["facts"].as_array().unwrap_or(&empty);
    if rows.is_empty() {
        println!("No hay hechos registrados para este proyecto.");
        return;
    }
    println!("{:<14} {:<20} {:<12} VALOR", "TIPO", "CLAVE", "ESTADO");
    for f in rows {
        let text = |k: &str| f[k].as_str().unwrap_or("—").to_string();
        println!(
            "{:<14} {:<20} {:<12} {}",
            text("kind"),
            text("key"),
            text("status"),
            text("value")
        );
    }
}

fn print_usage(v: &Value) {
    let empty = Vec::new();
    let rows = v["usage"].as_array().unwrap_or(&empty);
    if rows.is_empty() {
        println!("Sin uso registrado en los últimos {} días.", v["days"]);
        return;
    }
    println!(
        "{:<12} {:<26} {:<10} {:>5} {:>12} {:>12}",
        "PROVEEDOR", "MODELO", "ORIGEN", "RUNS", "ENTRADA", "SALIDA"
    );
    for u in rows {
        let text = |k: &str| u[k].as_str().unwrap_or("—").to_string();
        println!(
            "{:<12} {:<26} {:<10} {:>5} {:>12} {:>12}",
            text("provider_id"),
            text("model_id"),
            if u["source"] == "REPORTED" {
                "informado"
            } else {
                "estimado"
            },
            u["runs"],
            u["tokens_in"],
            // Los CLIs informan solo el contexto de entrada: un 0 de salida sería falso (SYM-09).
            if u["source"] == "REPORTED" && u["tokens_out"].as_i64() == Some(0) {
                "—".to_string()
            } else {
                u["tokens_out"].to_string()
            }
        );
    }
    println!(
        "«estimado»: el CLI no informó tokens; es una aproximación (~4 caracteres por token)."
    );
}

/// Resuelve las rutas relativas de `--attach` contra el cwd del usuario antes de mandarlas al daemon.
fn resolve_attachments(paths: &[PathBuf]) -> Vec<String> {
    let cwd = std::env::current_dir().ok();
    paths
        .iter()
        .map(|p| {
            let resolved = if p.is_relative() {
                cwd.as_ref().map_or_else(|| p.clone(), |dir| dir.join(p))
            } else {
                p.clone()
            };
            resolved.display().to_string()
        })
        .collect()
}

/// `same-provider` → `SAME_PROVIDER`: los flags aceptan la forma de CLI, la DB la suya.
fn db_value(flag: &str) -> String {
    flag.trim().to_ascii_uppercase().replace('-', "_")
}

fn human_duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, (secs % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_durations() {
        assert_eq!(human_duration(0), "0 s");
        assert_eq!(human_duration(59), "59 s");
        assert_eq!(human_duration(61), "1 min 1 s");
        assert_eq!(human_duration(3_725), "1 h 2 min");
    }

    #[test]
    fn flags_map_to_db_values() {
        use symphony_core::{ContextMode, FailoverPolicy};
        for (flag, want) in [
            ("any", FailoverPolicy::Any),
            ("same-provider", FailoverPolicy::SameProvider),
            ("none", FailoverPolicy::None),
        ] {
            assert_eq!(db_value(flag).parse::<FailoverPolicy>().ok(), Some(want));
        }
        assert_eq!(
            db_value("balanced").parse::<ContextMode>().ok(),
            Some(ContextMode::Balanced)
        );
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn spawn_and_send_parse_repeatable_attach_flag() {
        let cli = Cli::try_parse_from([
            "symphony",
            "spawn",
            "revisa",
            "--attach",
            "captura.png",
            "--attach",
            "spec.pdf",
        ])
        .unwrap();
        let Some(Cmd::Spawn { task, attach, .. }) = cli.command else {
            panic!("se esperaba Cmd::Spawn");
        };
        assert_eq!(task, "revisa");
        assert_eq!(
            attach,
            vec![PathBuf::from("captura.png"), PathBuf::from("spec.pdf")]
        );

        let cli = Cli::try_parse_from([
            "symphony",
            "send",
            "1",
            "mira esto",
            "--attach",
            "diagrama.jpg",
            "--attach",
            "datos.csv",
        ])
        .unwrap();
        let Some(Cmd::Send {
            agent,
            message,
            attach,
        }) = cli.command
        else {
            panic!("se esperaba Cmd::Send");
        };
        assert_eq!(agent, "1");
        assert_eq!(message, "mira esto");
        assert_eq!(
            attach,
            vec![PathBuf::from("diagrama.jpg"), PathBuf::from("datos.csv")]
        );
    }
}
