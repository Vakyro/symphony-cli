//! Tests de integración para comandos de agente (P06.S7).
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;

mod common;
use common::{fake_agent, stop_daemon, symphonyd};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// El CI no tiene CLIs reales: un `claude` falso (`<home>/../bin`) delante del PATH
/// deja un proveedor elegible.
fn path_with_fake_claude(home: &Path) -> std::ffi::OsString {
    let bin = home.parent().unwrap().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    if !claude.exists() {
        std::fs::copy(fake_agent(), &claude).unwrap();
    }
    let rest = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&rest))).unwrap()
}

fn symphony(home: &Path, cwd: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_symphony"))
        .current_dir(cwd)
        .args(args)
        .env("SYMPHONY_HOME", home)
        .env("SYMPHONYD", symphonyd())
        .env("PATH", path_with_fake_claude(home))
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn agent_lifecycle_cli_commands() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@test.local"]);
    git(&repo, &["config", "user.name", "Tester"]);
    std::fs::write(repo.join("README.md"), "# Test Project\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // 1. Spawn agente con decide_later (por defecto si no hay modelo)
    let (ok, stdout, stderr) = symphony(&home, &repo, &["spawn", "Agregar autenticación"]);
    assert!(ok, "spawn falló: {stdout}\n{stderr}");
    assert!(stdout.contains("agente allegro creado"), "salida: {stdout}");
    assert!(stdout.contains("READY"), "salida: {stdout}");

    // 2. Listar agentes
    let (ok, stdout, stderr) = symphony(&home, &repo, &["agents"]);
    assert!(ok, "agents falló: {stdout}\n{stderr}");
    assert!(stdout.contains("allegro"), "salida: {stdout}");
    assert!(stdout.contains("Agregar autenticación"), "salida: {stdout}");

    // 3. Inspeccionar agente
    let (ok, stdout, stderr) = symphony(&home, &repo, &["inspect", "1"]);
    assert!(ok, "inspect falló: {stdout}\n{stderr}");
    assert!(stdout.contains("AGENTE allegro"), "salida: {stdout}");
    assert!(stdout.contains("Agregar autenticación"), "salida: {stdout}");
    assert!(stdout.contains("worktree:"), "salida: {stdout}");

    // 4. Logs del agente
    let (ok, stdout, stderr) = symphony(&home, &repo, &["logs", "1"]);
    assert!(ok, "logs falló: {stdout}\n{stderr}");

    // 5. Diff del agente
    let (ok, stdout, stderr) = symphony(&home, &repo, &["diff", "1"]);
    assert!(ok, "diff falló: {stdout}\n{stderr}");

    // 6. Pause en un agente sin executor corriendo debe fallar amigablemente
    let (ok, stdout, stderr) = symphony(&home, &repo, &["pause", "1"]);
    assert!(!ok, "pause debía fallar sin executor: {stdout}\n{stderr}");
    assert!(stderr.contains("no tiene un executor") || stdout.contains("no tiene un executor"));

    // 7. Stop agente 1 (READY -> COMPLETED)
    let (ok, stdout, stderr) = symphony(&home, &repo, &["stop", "1"]);
    assert!(ok, "stop falló: {stdout}\n{stderr}");
    assert!(stdout.contains("detenido"), "salida: {stdout}");

    // 8. Spawn agente 2 y terminarlo con kill (READY -> CANCELLED)
    let (ok, stdout, stderr) = symphony(&home, &repo, &["spawn", "Segunda tarea"]);
    assert!(ok, "spawn #2 falló: {stdout}\n{stderr}");
    assert!(stdout.contains("agente adagio creado"), "salida: {stdout}");

    let (ok, stdout, stderr) = symphony(&home, &repo, &["kill", "2"]);
    assert!(ok, "kill falló: {stdout}\n{stderr}");
    assert!(stdout.contains("terminado"), "salida: {stdout}");

    // 9. Efímeros: los dos desaparecen (también de `--all`) y dejan su resumen en SYMPHONY.md.
    // El retiro es asíncrono: se espera a que termine.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (ok, stdout, stderr) = symphony(&home, &repo, &["agents", "--all"]);
        assert!(
            ok,
            "agents --all falló: {stdout}
{stderr}"
        );
        if stdout.contains("No hay agentes activos.") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "salida: {stdout}");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let md = std::fs::read_to_string(repo.join(".symphony/SYMPHONY.md")).unwrap();
    assert!(md.contains("**allegro**"), "{md}");
    assert!(md.contains("**adagio**"), "{md}");

    // 10. Cleanup daemon
    let stopped = stop_daemon(&home);
    assert!(
        stopped.status.success(),
        "daemon stop falló: {}",
        String::from_utf8_lossy(&stopped.stderr)
    );
}
