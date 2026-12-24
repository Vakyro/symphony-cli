//! P05.S5: adapter de Codex contra fixtures reales (L1) y la suite de contrato.
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use symphony_adapter_codex::{
    CodexAdapter, fixtures_dir, hook_command_line, hook_overrides, quota_from_rollout,
};
use symphony_adapter_common::contract::{self, Fixtures};
use symphony_adapter_common::{
    AgentEvent, HookCommand, ProviderAdapter, ResumeRequest, SpawnRequest,
};
use symphony_core::FailureType;

fn adapter() -> CodexAdapter {
    CodexAdapter {
        binary: Some(std::env::current_exe().unwrap()),
        ..CodexAdapter::default()
    }
}

fn lines(file: &str) -> Vec<String> {
    std::fs::read_to_string(fixtures_dir().join(file))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn expected_stream(line: &str) -> Vec<&'static str> {
    let v: Value = serde_json::from_str(line).unwrap();
    match (v["type"].as_str().unwrap(), v["item"]["type"].as_str()) {
        ("thread.started", _) => vec!["AgentStarted"],
        ("item.completed", Some("agent_message")) => vec!["AssistantText"],
        // "Reconnecting… (stream disconnected…)": red, transitoria.
        ("error", _) => vec!["ProviderError"],
        // Uso de contexto del turno (P07.5.S6).
        ("turn.completed", _) => vec!["TurnUsage"],
        _ => vec![],
    }
}

/// `true` si `parse_standard_hook` emitiría `ToolOutput` para este hook (P17.S5):
/// `tool_response` presente y con representación de texto no vacía.
fn bash_response_non_empty(v: &Value) -> bool {
    v.get("tool_response")
        .map(|r| match r {
            Value::String(s) => !s.is_empty(),
            other => !other.is_null(),
        })
        .unwrap_or(false)
}

fn expected_hook(v: &Value) -> Vec<&'static str> {
    match (
        v["hook_event_name"].as_str().unwrap(),
        v["tool_name"].as_str().unwrap_or(""),
    ) {
        ("SessionStart", _) => vec!["AgentStarted"],
        ("UserPromptSubmit", _) => vec!["TurnStarted"],
        ("PreToolUse", "Bash") => vec!["CommandRequested"],
        ("PreToolUse", _) => vec!["ToolRequested"],
        ("PostToolUse", "Bash") => {
            let mut want = vec!["CommandFinished"];
            if bash_response_non_empty(v) {
                want.push("ToolOutput");
            }
            want
        }
        ("PostToolUse", "apply_patch") => vec!["ToolFinished", "FileModified"],
        ("PostToolUse", _) => vec!["ToolFinished"],
        ("Stop", _) => vec!["TurnFinished"],
        ("SessionEnd", _) => vec!["AgentStopped"],
        _ => vec![],
    }
}

fn fixtures() -> Fixtures {
    let mut stream: Vec<(String, Vec<&'static str>)> = lines("exec-stream.jsonl")
        .into_iter()
        .map(|l| {
            let want = expected_stream(&l);
            (l, want)
        })
        .collect();
    stream.push((r#"{"type":"turn.failed","error":{"message":"You've hit your usage limit. Try again at 5 PM."}}"#.into(), vec!["ProviderError"]));
    let hooks = lines("hooks.jsonl")
        .into_iter()
        .map(|l| {
            let v: Value = serde_json::from_str(&l).unwrap();
            let want = expected_hook(&v);
            (v, want)
        })
        .collect();
    Fixtures {
        stream,
        hooks,
        errors: vec![
            ("You've hit your usage limit. Upgrade to Pro or try again at 5 PM.".into(), FailureType::DailyQuota),
            ("unexpected status 429 Too Many Requests".into(), FailureType::TempRateLimit),
            ("401 Unauthorized: run `codex login` (Authorization: Bearer sk-proj-XXXXXXXXXXXXXXXXXXXXXXXX)".into(), FailureType::Auth),
            ("Reconnecting... 2/5 (stream disconnected before completion: Host desconocido. (os error 11001))".into(), FailureType::Network),
            ("The model `gpt-9` does not exist or you do not have access to it.".into(), FailureType::ModelUnavailable),
        ],
    }
}

#[test]
fn passes_the_contract_suite_with_real_fixtures() {
    let f = fixtures();
    assert!(
        f.stream.len() >= 10 && f.hooks.len() >= 6,
        "fixtures incompletos"
    );
    let failures = contract::check(&adapter(), &f);
    assert!(
        failures.is_empty(),
        "fallas del contrato:\n{}",
        failures.join("\n")
    );
}

#[test]
fn network_reconnects_are_transient_warnings_are_ignored() {
    let a = adapter();
    let warn = lines("exec-stream.jsonl")
        .into_iter()
        .find(|l| l.contains("bypass-hook-trust"))
        .unwrap();
    assert!(
        a.parse_stream_line(&warn).is_empty(),
        "el aviso de bypass-hook-trust no es una falla"
    );
    let events = a.parse_stream_line(
        r#"{"type":"error","message":"Reconnecting... 5/5 (waiting for network)"}"#,
    );
    let [AgentEvent::ProviderError(e)] = events.as_slice() else {
        panic!("{events:?}")
    };
    assert!(e.transient && e.failure_type == FailureType::Network);
}

#[test]
fn spawn_reads_prompt_from_stdin_and_injects_hooks_with_c() {
    let a = adapter();
    let hook = HookCommand {
        program: "C:\\Program Files\\Symphony\\symphony.exe".into(),
        args: vec!["hook".into(), "emit".into()],
    };
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "gpt-5.6-luna".into(),
        prompt: "hola".into(),
        session_id: None,
        attachments: Vec::new(),
        hook: Some(hook.clone()),
        env: vec![("SYMPHONY_AGENT_ID".into(), "a1".into())],
    };
    let spec = a.spawn_spec(&req).unwrap();
    let args: Vec<String> = spec
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert_eq!(&args[..3], ["exec", "-s", "workspace-write"]);
    assert_eq!(
        args.last().map(String::as_str),
        Some("-"),
        "el prompt va por stdin"
    );
    assert!(
        args.contains(&"--json".to_string())
            && args.contains(&"--dangerously-bypass-hook-trust".to_string())
    );
    let overrides: Vec<&String> = args
        .iter()
        .zip(args.iter().skip(1))
        .filter(|(k, _)| *k == "-c")
        .map(|(_, v)| v)
        .collect();
    // 6 hooks + el broker MCP del contexto (command, args, env, tool_timeout_sec).
    assert_eq!(overrides.len(), 10);
    assert!(overrides.iter().any(|o| o.starts_with(
        r#"mcp_servers.symphony-context.command="C:\\Program Files\\Symphony\\symphony.exe""#
    )));
    assert!(
        overrides
            .iter()
            .any(|o| *o == "mcp_servers.symphony-context.args=[\"mcp\",\"serve\"]")
    );
    assert!(
        overrides
            .iter()
            .any(|o| *o == "mcp_servers.symphony-context.env={SYMPHONY_AGENT_ID=\"a1\"}")
    );
    // Codex corta las herramientas MCP a los 300 s si no se le dice otra cosa.
    assert!(
        overrides
            .iter()
            .any(|o| *o == "mcp_servers.symphony-context.tool_timeout_sec=1900")
    );
    assert!(
        overrides
            .iter()
            .any(|o| o.starts_with("hooks.PreToolUse=[{hooks=[{type=\"command\",command="))
    );
    assert!(a.close_stdin_after_prompt());
    assert!(
        a.encode_user_message("x").is_none(),
        "Codex: mensajes solo entre turnos (ADR-0005)"
    );

    let resume = a
        .resume_spec(&ResumeRequest {
            spawn: req,
            cli_session_id: "01a0d481".into(),
        })
        .unwrap();
    let rargs: Vec<String> = resume
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert_eq!(&rargs[..2], ["exec", "resume"]);
    assert_eq!(&rargs[rargs.len() - 2..], ["01a0d481", "-"]);
    assert!(rargs.contains(&"sandbox_mode=\"workspace-write\"".to_string()));
}

#[test]
fn hook_command_uses_the_shell_codex_runs() {
    let hook = HookCommand {
        program: "C:\\Users\\Leo O'Brien\\symphony.exe".into(),
        args: vec!["hook".into(), "emit".into()],
    };
    let line = hook_command_line(&hook);
    if cfg!(windows) {
        // PowerShell: `&` + comillas simples, '' escapa la comilla (P01 Test B).
        assert_eq!(
            line,
            r"& 'C:\Users\Leo O''Brien\symphony.exe' 'hook' 'emit'"
        );
    } else {
        assert_eq!(
            line,
            r"'C:\Users\Leo O'\''Brien\symphony.exe' 'hook' 'emit'"
        );
    }
    // El override es TOML válido.
    let o = &hook_overrides(&hook)[0];
    let table: toml_edit::DocumentMut = o.parse().unwrap();
    let cmd = table["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert_eq!(cmd, line);
}

#[test]
fn quota_comes_from_the_rollout_file() {
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    // Forma real del rollout (docs/research/cli-codex.md §7).
    std::fs::write(
        &rollout,
        concat!(
            r#"{"type":"session_meta","payload":{}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":6.0,"window_minutes":300,"resets_at":1790275539},"secondary":{"used_percent":32.0,"window_minutes":10080,"resets_at":1790479002}}}}"#, "\n",
        ),
    )
    .unwrap();
    let q = quota_from_rollout(&rollout);
    assert_eq!(q.len(), 2);
    assert_eq!(
        (q[0].window.as_str(), q[0].used_fraction, q[0].resets_at),
        ("five_hour", 0.06, Some(1790275539))
    );
    assert_eq!(
        (q[1].window.as_str(), q[1].used_fraction),
        ("seven_day", 0.32)
    );
    assert!(quota_from_rollout(&dir.path().join("no-existe")).is_empty());
}

/// P07.5.S6: `turn.completed` reporta el uso de contexto del turno.
#[test]
fn turn_completed_reports_turn_usage() {
    let line = r#"{"type":"turn.completed","usage":{"input_tokens":24763,"cached_input_tokens":20000,"output_tokens":120}}"#;
    assert_eq!(
        adapter().parse_stream_line(line),
        vec![AgentEvent::TurnUsage {
            context_tokens: 24763
        }]
    );
}

#[test]
fn extra_mcp_servers_become_c_overrides() {
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "gpt-5.6-luna".into(),
        prompt: "hola".into(),
        session_id: None,
        attachments: Vec::new(),
        hook: None,
        env: vec![(
            "SYMPHONY_MCP_EXTRA".into(),
            serde_json::json!([
                { "name": "fs", "transport": "stdio", "command": "npx", "args": ["-y", "server-fs"], "env": { "RAIZ": "." } },
                { "name": "remoto", "transport": "http", "url": "https://example.test/mcp" }
            ])
            .to_string(),
        )],
    };
    let spec = adapter().spawn_spec(&req).unwrap();
    let args: Vec<String> = spec
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    for want in [
        "mcp_servers.fs.command=\"npx\"",
        "mcp_servers.fs.args=[\"-y\",\"server-fs\"]",
        "mcp_servers.fs.env={\"RAIZ\"=\".\"}",
        "mcp_servers.remoto.url=\"https://example.test/mcp\"",
    ] {
        assert!(args.iter().any(|a| a == want), "falta {want}: {args:?}");
    }
    assert!(
        !spec.env.iter().any(|(k, _)| k == "SYMPHONY_MCP_EXTRA"),
        "las variables internas no deben propagarse al entorno del proceso CLI"
    );
}

#[test]
fn native_codex_is_found_in_both_npm_layouts() {
    use symphony_adapter_codex::native_codex_in;
    let d = tempfile::tempdir().unwrap();
    let touch = |rel: &str| {
        let p = d.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"x").unwrap();
        p
    };
    assert_eq!(native_codex_in(d.path()), None);
    // Disposición nueva: `vendor/<triple>/bin/codex.exe` directo en el paquete.
    let flat = touch("node_modules/@openai/codex/vendor/x86_64-pc-windows-msvc/bin/codex.exe");
    assert_eq!(native_codex_in(d.path()), Some(flat));
    // Disposición anterior: el subpaquete de plataforma; gana por ser la que ya se conocía.
    let nested = touch(
        "node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe",
    );
    assert_eq!(native_codex_in(d.path()), Some(nested));
}

/// P11.5.S2: el sandbox sale de la config; el valor por defecto sigue siendo `workspace-write`.
#[test]
fn sandbox_comes_from_the_config() {
    let a = CodexAdapter {
        sandbox: "read-only".into(),
        ..adapter()
    };
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "gpt-5.6-luna".into(),
        prompt: "hola".into(),
        session_id: None,
        attachments: Vec::new(),
        hook: None,
        env: vec![],
    };
    let args: Vec<String> = a
        .spawn_spec(&req)
        .unwrap()
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert_eq!(&args[..3], ["exec", "-s", "read-only"]);
    assert!(!args.iter().any(|a| a == "workspace-write"), "{args:?}");
}

/// ADR-0019: en el harness de Symphony Codex pierde el shell y la lectura de imágenes; el broker
/// recibe la marca para sumar sus herramientas. Sin la marca todo queda igual.
#[test]
fn the_symphony_harness_turns_off_codexs_own_tools() {
    let hook = HookCommand {
        program: "symphony".into(),
        args: vec!["hook".into(), "emit".into()],
    };
    let args_for = |env: Vec<(String, String)>| -> Vec<String> {
        let req = SpawnRequest {
            worktree: std::env::temp_dir(),
            model: "gpt-6-luna".into(),
            prompt: "hola".into(),
            session_id: None,
            attachments: Vec::new(),
            hook: Some(hook.clone()),
            env,
        };
        adapter()
            .spawn_spec(&req)
            .unwrap()
            .args
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    };
    let on = args_for(vec![("SYMPHONY_HARNESS".into(), "1".into())]);
    let disabled: Vec<&String> = on
        .iter()
        .zip(on.iter().skip(1))
        .filter(|(k, _)| *k == "--disable")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(
        disabled,
        ["shell_tool", "unified_exec", "view_image"],
        "{on:?}"
    );
    assert!(on.iter().any(
        |o| o.contains("mcp_servers.symphony-context.env={") && o.contains("SYMPHONY_HARNESS")
    ));
    assert!(!args_for(vec![]).iter().any(|a| a == "--disable"));
}

/// Sin broker (sin hook, o `SYMPHONY_NO_MCP`) no se apagan las herramientas: quedaría sin ninguna.
#[test]
fn the_harness_keeps_codexs_tools_when_there_is_no_broker() {
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "gpt-6-luna".into(),
        prompt: "hola".into(),
        session_id: None,
        attachments: Vec::new(),
        hook: None,
        env: vec![("SYMPHONY_HARNESS".into(), "1".into())],
    };
    let args: Vec<String> = adapter()
        .spawn_spec(&req)
        .unwrap()
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(!args.iter().any(|a| a == "--disable"), "{args:?}");
}

/// Real (codex 0.164, 2026-10-24): sin créditos es cuota agotada, no una caída sin causa.
#[test]
fn out_of_credits_is_a_quota_that_asks_for_failover() {
    let e = adapter()
        .parse_error("Your workspace is out of credits. Ask your workspace owner to refill in order to continue.")
        .expect("se reconoce");
    assert_eq!(e.failure_type, FailureType::DailyQuota);
    assert!(!e.transient);
    // Y la línea tal como llega por stdout.
    let line = r#"{"type":"error","message":"Your workspace is out of credits. Ask your workspace owner to refill in order to continue."}"#;
    let events = adapter().parse_stream_line(line);
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            symphony_adapter_common::AgentEvent::ProviderError(e)
                if e.failure_type == FailureType::DailyQuota
        )),
        "{events:?}"
    );
}

#[test]
fn attachments_pass_images_via_flag_and_frame_only_documents() {
    use symphony_core::Attachment;

    let a = adapter();
    let img1 = Attachment::from_path("/tmp/captura.png");
    let img2 = Attachment::from_path("/tmp/otra.webp");
    let doc = Attachment::from_path("/tmp/spec.pdf");
    let other = Attachment::from_path("/tmp/datos.bin");
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "gpt-6-luna".into(),
        prompt: "revisa".into(),
        session_id: None,
        attachments: vec![img1.clone(), doc.clone(), img2.clone(), other.clone()],
        hook: None,
        env: Vec::new(),
    };

    let args_of = |spec: symphony_adapter_common::ProcessSpec| -> Vec<String> {
        spec.args
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    };

    // `spawn_spec` pasa `-i` solo para imágenes y antes de `--json` (para no tragarse `-`).
    let spawn_args = args_of(a.spawn_spec(&req).unwrap());
    assert!(
        spawn_args
            .windows(2)
            .any(|w| w == ["-i", "/tmp/captura.png"]),
        "{spawn_args:?}"
    );
    assert!(
        spawn_args.windows(2).any(|w| w == ["-i", "/tmp/otra.webp"]),
        "{spawn_args:?}"
    );
    let json_pos = spawn_args.iter().position(|x| x == "--json").unwrap();
    let last_img_pos = spawn_args.iter().rposition(|x| x == "-i").unwrap();
    assert!(last_img_pos < json_pos, "{spawn_args:?}");
    assert!(
        !spawn_args
            .iter()
            .any(|x| x.contains("spec.pdf") || x.contains("datos.bin")),
        "{spawn_args:?}"
    );
    assert_eq!(spawn_args.last().map(String::as_str), Some("-"));

    // `resume_spec` también pasa `-i` antes de `--json` para no tragarse `thread-1`.
    let resume_args = args_of(
        a.resume_spec(&ResumeRequest {
            spawn: req.clone(),
            cli_session_id: "thread-1".into(),
        })
        .unwrap(),
    );
    assert!(
        resume_args
            .windows(2)
            .any(|w| w == ["-i", "/tmp/captura.png"]),
        "{resume_args:?}"
    );
    assert!(
        resume_args
            .windows(2)
            .any(|w| w == ["-i", "/tmp/otra.webp"]),
        "{resume_args:?}"
    );
    let rjson_pos = resume_args.iter().position(|x| x == "--json").unwrap();
    let rlast_img_pos = resume_args.iter().rposition(|x| x == "-i").unwrap();
    assert!(rlast_img_pos < rjson_pos, "{resume_args:?}");
    assert!(!resume_args.iter().any(|x| x.contains("spec.pdf")));
    assert_eq!(
        &resume_args[resume_args.len() - 2..],
        ["thread-1", "-"],
        "{resume_args:?}"
    );

    // `frame_attachments` omite las imágenes ya pasadas con `-i` y cita el resto.
    let framed = a.frame_attachments("revisa", &req.attachments);
    assert!(framed.contains("spec.pdf (application/pdf)"), "{framed}");
    assert!(
        framed.contains("datos.bin (application/octet-stream)"),
        "{framed}"
    );
    assert!(!framed.contains("captura.png"), "{framed}");
    assert!(!framed.contains("otra.webp"), "{framed}");

    // Solo imágenes → prompt sin cambios.
    assert_eq!(a.frame_attachments("solo foto", &[img1, img2]), "solo foto");
}
