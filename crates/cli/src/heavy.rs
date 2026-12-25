//! Turno para comandos pesados (compilar, probar, instalar) en la cola del daemon (`op.begin` /
//! `op.end`). Lo piden el `shell` del harness y, para los CLIs que no usan el harness ni hooks
//! (Antigravity, Junie), los envoltorios: este mismo binario enlazado como `cargo`, `npm`… en
//! una carpeta que el daemon pone primero en su `PATH` (ADR-0028 §3).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::client;

/// Marca a los hijos de un comando que ya tiene turno: `npm test` que llama a `pnpm` no pide otro.
const HELD: &str = "SYMPHONY_OP_HELD";
/// Un envoltorio no puede negarse (rompería al CLI): tras esta espera corre igual.
const SHIM_MAX_WAIT: Duration = Duration::from_secs(10 * 60);

pub enum Turn {
    /// Corre sin ocupar un slot: es barato, o no hay daemon a quien preguntar.
    Free,
    /// Tiene un slot; hay que soltarlo con [`end`].
    Held(String),
    /// No hubo lugar: la razón, para el modelo.
    Denied(String),
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Pide turno para `command`.
pub async fn begin(home: &Path, agent: &str, command: &str) -> Turn {
    if std::env::var_os(HELD).is_some()
        || !symphony_scheduler::classify("shell", Some(command)).is_heavy()
    {
        return Turn::Free;
    }
    let provider = var("SYMPHONY_PROVIDER");
    let wait =
        symphony_adapter_common::hooks::HoldTimes::for_provider(provider.as_deref()).client_secs;
    let op = format!("shell:{}", symphony_core::RunId::new());
    let params = json!({ "op": op, "command": command, "provider": provider, "agent_id": agent });
    let asked = async {
        let mut conn = client::connect_or_start(home).await.ok()?;
        client::call_within(&mut conn, "op.begin", params, Duration::from_secs(wait))
            .await
            .ok()
    }
    .await;
    match asked {
        Some(v) if v["decision"] == "deny" => {
            Turn::Denied(v["reason"].as_str().unwrap_or("en cola").to_string())
        }
        Some(v) if v["held"] == true => Turn::Held(op),
        _ => Turn::Free,
    }
}

pub async fn end(home: &Path, op: &str) {
    if let Ok(mut conn) = client::connect_or_start(home).await {
        let _ = client::call(&mut conn, "op.end", json!({ "op": op })).await;
    }
}

/// `Some(programa)` si este proceso es un envoltorio (`…/shims/cargo.exe`).
pub fn shim_name() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let in_shims = exe.parent()?.file_name()? == symphony_adapter_common::SHIMS_DIR;
    let name = exe.file_stem()?.to_str()?.to_string();
    (in_shims && symphony_adapter_common::SHIMS.contains(&name.as_str())).then_some(name)
}

/// El programa de verdad: el primero del `PATH` que no está en la carpeta de envoltorios.
fn real_program(name: &str, shims: &Path) -> Option<PathBuf> {
    let same = |a: &Path| {
        std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(shims).ok())
            .is_some_and(|(a, b)| a == b)
    };
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"]
            .iter()
            .map(|ext| format!("{name}.{ext}"))
            .collect()
    } else {
        vec![name.to_string()]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| !same(d))
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
}

/// Corre el programa real con los mismos argumentos y la misma terminal, dentro de su turno.
/// Devuelve su código de salida.
pub fn run_shim(name: &str) -> i32 {
    let shims = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let Some(program) = real_program(name, &shims) else {
        eprintln!("{name}: no está instalado (no aparece en el PATH)");
        return 127;
    };
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let line = std::iter::once(name.to_string())
        .chain(args.iter().map(|a| a.to_string_lossy().into_owned()))
        .collect::<Vec<_>>()
        .join(" ");
    let held = wait_turn(&line);
    let status = std::process::Command::new(&program)
        .args(&args)
        .env(HELD, "1")
        .status();
    if let Some((rt, home, op)) = held {
        rt.block_on(end(&home, &op));
    }
    match status {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("{name}: no se pudo ejecutar {}: {e}", program.display());
            126
        }
    }
}

/// Espera el turno. `None` = corre sin slot (barato, sin daemon o tras [`SHIM_MAX_WAIT`]).
fn wait_turn(line: &str) -> Option<(tokio::runtime::Runtime, PathBuf, String)> {
    let agent = var("SYMPHONY_AGENT_ID")?;
    let home = PathBuf::from(var("SYMPHONY_HOME")?);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let started = Instant::now();
    while started.elapsed() < SHIM_MAX_WAIT {
        match rt.block_on(begin(&home, &agent, line)) {
            Turn::Free => return None,
            Turn::Held(op) => return Some((rt, home, op)),
            // El daemon ya esperó lo suyo dentro de `begin`: se vuelve a la cola.
            Turn::Denied(_) => std::thread::sleep(Duration::from_secs(1)),
        }
    }
    None
}
