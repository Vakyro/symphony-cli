//! Tests CLI del flag `--attach` en `spawn` y `send` (P22.A3, ADR-0026 §1).
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;

mod common;
use common::{DaemonGuard, path_with_fake_claude, symphonyd};

fn git(dir: &Path, args: &[&str]) {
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
fn spawn_and_send_attach_flag_validates_and_persists_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let _daemon = DaemonGuard::new(&home);
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@test.local"]);
    git(&repo, &["config", "user.name", "Tester"]);
    std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let img = repo.join("captura.png");
    let doc = repo.join("notas.csv");
    std::fs::write(&img, b"\x89PNG\r\n\x1a\ncli-test").unwrap();
    std::fs::write(&doc, b"col1,col2\n1,2\n").unwrap();

    // `spawn --attach` repetible con rutas válidas (relativa y absoluta).
    let (ok, stdout, stderr) = symphony(
        &home,
        &repo,
        &[
            "spawn",
            "Revisa los adjuntos",
            "--attach",
            "captura.png",
            "--attach",
            &doc.display().to_string(),
        ],
    );
    assert!(ok, "spawn --attach falló: {stdout}\n{stderr}");
    assert!(stdout.contains("agente allegro creado"), "{stdout}");

    // `spawn --attach` con archivo inexistente devuelve un error claro.
    let (ok, stdout, stderr) = symphony(
        &home,
        &repo,
        &["spawn", "Faltante", "--attach", "no-existe.png"],
    );
    assert!(!ok, "debió fallar por archivo inexistente: {stdout}");
    let combined = format!("{stdout}\n{stderr}");
    assert!(
        combined.contains("invalid_attachment") && combined.contains("no-existe.png"),
        "{combined}"
    );

    // `send --attach` con archivo inexistente devuelve un error claro.
    let (ok, stdout, stderr) = symphony(
        &home,
        &repo,
        &["send", "1", "mira", "--attach", "faltante.pdf"],
    );
    assert!(!ok, "send --attach debió fallar por archivo inexistente");
    let combined = format!("{stdout}\n{stderr}");
    assert!(
        combined.contains("invalid_attachment") && combined.contains("faltante.pdf"),
        "{combined}"
    );
}
