//! Tests `trycmd` del binario `symphony` (STACK §24.2).
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
use common::{DaemonGuard, symphonyd};

#[test]
fn cli_commands() {
    let home = tempfile::tempdir().unwrap();
    let _daemon = DaemonGuard::new(&home.path().join("home"));
    trycmd::TestCases::new()
        .env(
            "SYMPHONY_HOME",
            home.path().join("home").display().to_string(),
        )
        .env("SYMPHONYD", symphonyd().display().to_string())
        .case("tests/cmd/*.toml")
        .case("tests/cmd/*.md");
}

/// `symphony talk` solo acepta nombres que sirven de carpeta y nunca sale de la suya.
#[test]
fn talk_rejects_names_that_are_paths_and_lists_what_exists() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_symphony"))
            .args(args)
            .env("SYMPHONY_USER_HOME", home.path())
            .output()
            .unwrap()
    };
    for bad in ["../fuera", "a/b", "c:x", ""] {
        assert!(!run(&["talk", bad]).status.success(), "{bad}");
    }
    assert!(!home.path().join("talk").exists());
    std::fs::create_dir_all(home.path().join("talk/ideas")).unwrap();
    let out = run(&["talk", "--list"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ideas");
}
