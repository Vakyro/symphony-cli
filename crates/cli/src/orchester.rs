//! `symphony orchester "<mensaje>"` (P19.S5): un planeador escribe el plan, se muestra con el
//! profile y el esfuerzo de cada tarea, y solo si el usuario lo aprueba se lanza el lote.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use miette::miette;
use serde_json::json;
use symphony_tui::orchester::render_plan;

use crate::client;

/// Cuánto se espera al planeador antes de rendirse (el plan lo escribe un LLM).
const PLAN_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const POLL: Duration = Duration::from_secs(2);

pub struct Options {
    pub message: String,
    pub effort: Option<String>,
    pub profile: Option<String>,
    pub yes: bool,
    pub max_parallel: Option<usize>,
}

fn confirm(question: &str) -> bool {
    print!("{question} [s/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).is_ok()
        && matches!(
            line.trim().to_lowercase().as_str(),
            "s" | "si" | "sí" | "y" | "yes"
        )
}

pub async fn run(home: &Path, cwd: PathBuf, opts: Options) -> miette::Result<()> {
    let mut conn = client::connect_or_start(home).await?;
    let root = cwd.display().to_string();
    let started = client::call(
        &mut conn,
        "orchester.plan",
        json!({ "project_root": root, "message": opts.message, "profile": opts.profile }),
    )
    .await?;
    let agent = started["agent_id"]
        .as_str()
        .ok_or_else(|| miette!("el daemon no devolvió el agente planeador"))?
        .to_string();
    println!(
        "Planeador {} ({}) escribiendo el plan…",
        started["task_code"].as_str().unwrap_or("?"),
        started["model"].as_str().unwrap_or("modelo por elegir")
    );

    let deadline = Instant::now() + PLAN_TIMEOUT;
    let status = loop {
        let s = client::call(
            &mut conn,
            "orchester.status",
            json!({ "agent": agent, "project_root": root, "delegate": true, "effort": opts.effort }),
        )
        .await?;
        if let Some(e) = s["error"].as_str() {
            return Err(miette!("el planeador falló: {e}"));
        }
        if s["ready"].as_bool() == Some(true) {
            break s;
        }
        if Instant::now() > deadline {
            return Err(miette!(
                "el planeador no terminó en {} min (agente {agent}); revísalo con `symphony inspect {agent}`",
                PLAN_TIMEOUT.as_secs() / 60
            ));
        }
        tokio::time::sleep(POLL).await;
    };

    print!("\n{}", render_plan(&status));
    if !opts.yes && !confirm("\n¿Lanzar estos agentes?") {
        println!("Cancelado. El plan queda en el planeador {agent}; no se lanzó nada.");
        return Ok(());
    }
    let launched = client::call(
        &mut conn,
        "orchester.launch",
        json!({
            "agent": agent,
            "project_root": root,
            "delegations": status["delegations"],
            "max_parallel": opts.max_parallel,
        }),
    )
    .await?;
    println!(
        "Lote lanzado ({} simultáneos). Sigue el avance con `symphony agents`:",
        launched["parallel"].as_u64().unwrap_or(0)
    );
    for a in launched["agents"].as_array().into_iter().flatten() {
        println!(
            "  {} [{}] {}",
            a["task_code"].as_str().unwrap_or("?"),
            a["id"].as_str().unwrap_or("?"),
            a["state"].as_str().unwrap_or("?")
        );
    }
    Ok(())
}
