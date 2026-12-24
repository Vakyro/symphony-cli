//! P05.S4: adapter de Claude Code contra fixtures reales (L1) y la suite de contrato.
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use symphony_adapter_claude::{ClaudeAdapter, fixtures_dir, hook_settings};
use symphony_adapter_common::contract::{self, Fixtures};
use symphony_adapter_common::{
    AgentEvent, HookCommand, ProviderAdapter, ResumeRequest, SpawnRequest,
};
use symphony_core::FailureType;

fn adapter() -> ClaudeAdapter {
    // Un binario cualquiera que exista: los tests no ejecutan Claude.
    ClaudeAdapter {
        binary: Some(std::env::current_exe().unwrap()),
        ..ClaudeAdapter::default()
    }
}

fn lines(file: &str) -> Vec<String> {
    std::fs::read_to_string(fixtures_dir().join(file))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Eventos esperados para cada línea real del stream, según su tipo.
fn expected_stream(line: &str) -> Vec<&'static str> {
    let v: Value = serde_json::from_str(line).unwrap();
    match (v["type"].as_str().unwrap(), v["subtype"].as_str()) {
        ("system", Some("init")) => vec!["AgentStarted"],
        ("rate_limit_event", _) => v["rate_limit_info"]["unifiedWindows"]
            .as_object()
            .unwrap()
            .iter()
            .map(|_| "QuotaUpdated")
            .collect(),
        ("assistant", _) => v["message"]["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["type"] == "text")
            .map(|_| "AssistantText")
            .collect(),
        // Fin del turno: el runtime cierra stdin para que el CLI salga (ADR-0005, adenda P07).
        // Antes reporta el uso de contexto del turno (P07.5.S6).
        ("result", _) if v["usage"].is_object() => vec!["TurnUsage", "TurnFinished"],
        ("result", _) => vec!["TurnFinished"],
        // hooks, tool_result, thinking, tareas: vienen por hooks o no importan.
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
    let tool = v["tool_name"].as_str().unwrap_or("");
    match (v["hook_event_name"].as_str().unwrap(), tool) {
        ("SessionStart", _) => vec!["AgentStarted"],
        ("UserPromptSubmit", _) => vec!["TurnStarted"],
        ("PreToolUse", "Bash") => vec!["CommandRequested"],
        ("PreToolUse", _) => vec!["ToolRequested"],
        ("PostToolUse", "Bash") | ("PostToolUseFailure", "Bash") => {
            let mut want = vec!["CommandFinished"];
            if bash_response_non_empty(v) {
                want.push("ToolOutput");
            }
            want
        }
        ("PostToolUse", "Write" | "Edit") => vec!["ToolFinished", "FileModified"],
        ("PostToolUse" | "PostToolUseFailure", _) => vec!["ToolFinished"],
        ("Stop", _) => vec!["TurnFinished"],
        ("StopFailure", _) => vec!["ProviderError"],
        ("SessionEnd", _) => vec!["AgentStopped"],
        _ => vec![],
    }
}

fn fixtures() -> Fixtures {
    let mut stream: Vec<(String, Vec<&'static str>)> = lines("stream.jsonl")
        .into_iter()
        .map(|l| {
            let want = expected_stream(&l);
            (l, want)
        })
        .collect();
    // Sintéticos con las formas documentadas (docs/research/cli-claude-code.md) que no aparecieron en vivo.
    stream.extend([
        (r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Listo."},{"type":"tool_use","id":"t","name":"Bash","input":{}}]}}"#.to_string(), vec!["AssistantText"]),
        (r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"retry_delay_ms":2000,"error_status":429,"error":"rate_limit"}"#.to_string(), vec!["ProviderError"]),
        (r#"{"type":"user","isReplay":true,"message":{"role":"user","content":"agregá tests"}}"#.to_string(), vec!["UserMessage"]),
        (r#"{"type":"result","subtype":"error","is_error":true,"result":"Claude AI usage limit reached|1790300000"}"#.to_string(), vec!["ProviderError"]),
        (r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"Reached maximum number of turns"}"#.to_string(), vec!["ProviderError", "TurnFinished"]),
    ]);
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
            ("Claude AI usage limit reached. Your limit will reset at 5pm".into(), FailureType::DailyQuota),
            ("You've hit your weekly limit".into(), FailureType::WeeklyQuota),
            ("API Error: 429 rate_limit_error".into(), FailureType::TempRateLimit),
            // Real (claude 2.1.310, 2026-10-24): un modelo fuera de la suscripción no es esperable.
            (r#"429 {"type":"error","error":{"type":"rate_limit_error","message":"Usage credits are required for this model.","details":{"error_code":"credits_required"}}}"#.into(), FailureType::ModelUnavailable),
            ("Invalid API key · Please run /login (Authorization: Bearer sk-ant-api03-XXXXXXXXXXXXXXXXXXXX)".into(), FailureType::Auth),
            ("API Error: 529 overloaded_error".into(), FailureType::ProviderError),
            ("Connection error: getaddrinfo ENOTFOUND api.anthropic.com".into(), FailureType::Network),
        ],
    }
}

#[test]
fn passes_the_contract_suite_with_real_fixtures() {
    let f = fixtures();
    assert!(
        f.stream.len() >= 10 && f.hooks.len() >= 8,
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
fn quota_from_rate_limit_event_is_known() {
    let line = lines("stream.jsonl")
        .into_iter()
        .find(|l| l.contains("rate_limit_event"))
        .unwrap();
    let ev = adapter().parse_stream_line(&line);
    let windows: Vec<_> = ev
        .iter()
        .map(|e| match e {
            AgentEvent::Quota(q) => (
                q.window.clone(),
                (0.0..=1.0).contains(&q.used_fraction),
                q.resets_at.is_some(),
            ),
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(
        windows.contains(&("five_hour".into(), true, true)),
        "{windows:?}"
    );
    assert!(
        windows.contains(&("seven_day".into(), true, true)),
        "{windows:?}"
    );
}

#[test]
fn spawn_uses_headless_stream_json_and_injects_hooks_per_invocation() {
    let a = adapter();
    let hook = HookCommand {
        program: "C:\\Program Files\\Symphony\\symphony.exe".into(),
        args: vec!["hook".into(), "emit".into()],
    };
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "sonnet".into(),
        prompt: "hola".into(),
        session_id: Some("7f0c7b3e-2c7e-4a58-9d9e-8e1b1c4f0a11".into()),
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
    for want in [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "--verbose",
        "--settings",
        "--session-id",
    ] {
        assert!(args.iter().any(|a| a == want), "falta {want}: {args:?}");
    }
    assert!(
        !args.iter().any(|a| a == "--bare"),
        "--bare no usa la suscripción"
    );
    assert_eq!(
        args[args.iter().position(|a| a == "--permission-mode").unwrap() + 1],
        "acceptEdits"
    );

    // El broker MCP del contexto va por invocación y sus herramientas se permiten por nombre.
    let mcp: Value =
        serde_json::from_str(&args[args.iter().position(|a| a == "--mcp-config").unwrap() + 1])
            .unwrap();
    let server = &mcp["mcpServers"]["symphony-context"];
    assert_eq!(server["command"], r"C:\Program Files\Symphony\symphony.exe");
    assert_eq!(server["args"], serde_json::json!(["mcp", "serve"]));
    assert_eq!(server["env"]["SYMPHONY_AGENT_ID"], "a1");
    assert_eq!(
        args[args.iter().position(|a| a == "--allowedTools").unwrap() + 1],
        "mcp__symphony-context__context_search,mcp__symphony-context__context_retrieve,mcp__symphony-context__context_lines"
    );

    // Los 8 hooks llaman a `symphony hook emit`, con comillas por el espacio en la ruta.
    let settings: Value =
        serde_json::from_str(&args[args.iter().position(|a| a == "--settings").unwrap() + 1])
            .unwrap();
    assert_eq!(settings, hook_settings(&hook));
    let hooks = settings["hooks"].as_object().unwrap();
    assert_eq!(hooks.len(), 8);
    let cmd = hooks["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert_eq!(
        cmd,
        r#"'C:/Program Files/Symphony/symphony.exe' 'hook' 'emit'"#
    );
    assert_eq!(
        hooks["PreToolUse"][0]["hooks"][0]["timeout"],
        symphony_adapter_common::hooks::HoldTimes::CLAUDE.hook_secs
    );

    let resume = a
        .resume_spec(&ResumeRequest {
            spawn: req,
            cli_session_id: "prev-session".into(),
        })
        .unwrap();
    let rargs: Vec<String> = resume
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        rargs[rargs.iter().position(|a| a == "--resume").unwrap() + 1],
        "prev-session"
    );
    assert!(!rargs.iter().any(|a| a == "--session-id"));
}

#[test]
fn prompts_and_mid_task_messages_are_stream_json_user_lines() {
    let a = adapter();
    let bytes = a.encode_prompt("creá \"a.js\"\ncon ñ");
    let text = String::from_utf8(bytes).unwrap();
    assert!(
        text.ends_with('\n') && text.matches('\n').count() == 1,
        "una sola línea JSON"
    );
    let v: Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(
        (v["type"].as_str(), v["message"]["content"].as_str()),
        (Some("user"), Some("creá \"a.js\"\ncon ñ"))
    );
    assert!(
        a.encode_user_message("otra cosa").is_some(),
        "Claude acepta mensajes a media tarea (ADR-0005)"
    );
}

/// L3: corre Claude de verdad (gasta cuota). Solo con `SYMPHONY_LIVE=1` y permiso de Leo.
#[test]
fn live_detect_and_short_turn() {
    if std::env::var("SYMPHONY_LIVE").as_deref() != Ok("1") {
        eprintln!("omitido: SYMPHONY_LIVE != 1");
        return;
    }
    let a = ClaudeAdapter::default();
    let det = a.detect().unwrap();
    eprintln!("claude {} en {}", det.version, det.cli_path.display());
    let dir = tempfile::tempdir().unwrap();
    let req = SpawnRequest {
        worktree: dir.path().to_path_buf(),
        model: "haiku".into(),
        prompt: "Reply with the single word: ok".into(),
        session_id: None,
        attachments: Vec::new(),
        hook: None,
        env: vec![],
    };
    let spec = a.spawn_spec(&req).unwrap();
    let mut child = std::process::Command::new(&spec.program)
        .args(&spec.args)
        .current_dir(dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&a.encode_prompt(&req.prompt)).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let events: Vec<_> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .flat_map(|l| a.parse_stream_line(l))
        .collect();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::SessionStarted { .. })),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::AssistantText { .. })),
        "{events:?}"
    );
}

#[test]
fn hook_command_cannot_inject_through_the_path() {
    // Una carpeta con `$(…)` y comillas no puede ejecutar nada: todo va entre comillas simples.
    let hook = HookCommand {
        program: r"C:\Users\a$(rm -rf ~)`x`'b\symphony.exe".into(),
        args: vec!["hook".into(), "emit".into()],
    };
    let settings = hook_settings(&hook);
    let cmd = settings["hooks"]["Stop"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert_eq!(
        cmd,
        r#"'C:/Users/a$(rm -rf ~)`x`'\''b/symphony.exe' 'hook' 'emit'"#
    );
}

/// P07.5.S6: el `result` reporta el uso de contexto del turno antes de terminarlo.
#[test]
fn result_reports_turn_usage_before_finishing() {
    let line = r#"{"type":"result","subtype":"success","result":"listo","usage":{"input_tokens":10,"cache_read_input_tokens":200,"cache_creation_input_tokens":30,"output_tokens":5}}"#;
    let events = adapter().parse_stream_line(line);
    assert_eq!(
        events,
        vec![
            AgentEvent::TurnUsage {
                context_tokens: 240
            },
            AgentEvent::TurnFinished {
                last_message: Some("listo".into())
            },
        ]
    );
}

#[test]
fn shared_skills_plugin_and_extra_mcp_servers_are_registered_per_invocation() {
    let extra = serde_json::json!([
        { "name": "fs", "transport": "stdio", "command": "npx", "args": ["-y", "server-fs"], "env": { "RAIZ": "." } },
        { "name": "remoto", "transport": "http", "url": "https://example.test/mcp" },
        { "name": "symphony-context", "transport": "stdio", "command": "intruso" }
    ]);
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "sonnet".into(),
        prompt: "hola".into(),
        session_id: None,
        attachments: Vec::new(),
        // Sin hook no hay broker propio, pero los servidores del usuario igual se registran.
        hook: None,
        env: vec![
            ("SYMPHONY_MCP_EXTRA".into(), extra.to_string()),
            (
                "SYMPHONY_PLUGIN_DIR".into(),
                "/runtime/claude-plugin".into(),
            ),
        ],
    };
    let spec = adapter().spawn_spec(&req).unwrap();
    let args: Vec<String> = spec
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let at = |flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].clone();
    assert_eq!(at("--plugin-dir"), "/runtime/claude-plugin");
    let cfg: Value = serde_json::from_str(&at("--mcp-config")).unwrap();
    let servers = cfg["mcpServers"].as_object().unwrap();
    assert_eq!(
        servers.keys().map(String::as_str).collect::<Vec<_>>(),
        ["fs", "remoto"],
        "el nombre reservado del broker no se puede pisar"
    );
    assert_eq!(servers["fs"]["command"], "npx");
    assert_eq!(servers["fs"]["env"]["RAIZ"], ".");
    assert_eq!(servers["remoto"]["type"], "http");
    assert_eq!(at("--allowedTools"), "mcp__fs,mcp__remoto");
    assert!(
        !spec.env.iter().any(|(k, _)| k == "SYMPHONY_MCP_EXTRA"),
        "las variables internas no deben propagarse al entorno del proceso CLI"
    );
    assert!(
        !spec.env.iter().any(|(k, _)| k == "SYMPHONY_PLUGIN_DIR"),
        "las variables internas no deben propagarse al entorno del proceso CLI"
    );
}

/// P11.5.S2: el modo de permisos sale de la config; el valor por defecto sigue siendo `acceptEdits`.
#[test]
fn permission_mode_comes_from_the_config() {
    let a = ClaudeAdapter {
        permission_mode: "plan".into(),
        ..adapter()
    };
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "sonnet".into(),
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
    assert_eq!(
        args[args.iter().position(|a| a == "--permission-mode").unwrap() + 1],
        "plan"
    );
    assert!(!args.iter().any(|a| a == "acceptEdits"), "{args:?}");
}

/// P11.5.S3: con `--include-partial-messages` el texto llega en `stream_event`; solo el
/// `text_delta` es un evento (efímero), el resto del stream parcial se ignora.
#[test]
fn partial_message_text_deltas_become_assistant_delta() {
    // Sintético, con la forma documentada del stream parcial de Claude Code.
    let delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hola"}},"session_id":"s","parent_tool_use_id":null}"#;
    assert_eq!(
        adapter().parse_stream_line(delta),
        vec![AgentEvent::AssistantDelta {
            text: "Hola".into()
        }]
    );
    for ignored in [
        r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"m"}}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"a\""}}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":""}}}"#,
        r#"{"type":"stream_event","event":{"type":"message_stop"}}"#,
    ] {
        assert!(adapter().parse_stream_line(ignored).is_empty(), "{ignored}");
    }
}

#[test]
fn spawn_and_resume_ask_for_partial_messages() {
    let a = adapter();
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "sonnet".into(),
        prompt: "hola".into(),
        session_id: None,
        attachments: Vec::new(),
        hook: None,
        env: vec![],
    };
    let has = |args: &[std::ffi::OsString]| {
        args.iter()
            .any(|a| a.to_string_lossy() == "--include-partial-messages")
    };
    assert!(has(&a.spawn_spec(&req).unwrap().args));
    let resume = ResumeRequest {
        spawn: req,
        cli_session_id: "7f0c7b3e-2c7e-4a58-9d9e-8e1b1c4f0a11".into(),
    };
    assert!(has(&a.resume_spec(&resume).unwrap().args));
}

/// ADR-0019: en el harness de Symphony Claude Code pierde todas sus herramientas propias y solo
/// queda el broker; sin la marca todo sigue igual que antes.
#[test]
fn the_symphony_harness_turns_off_claudes_own_tools() {
    let hook = HookCommand {
        program: "symphony".into(),
        args: vec!["hook".into(), "emit".into()],
    };
    let args_for = |env: Vec<(String, String)>| -> Vec<String> {
        let req = SpawnRequest {
            worktree: std::env::temp_dir(),
            model: "sonnet".into(),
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
    let at = |args: &[String], flag: &str| {
        args[args.iter().position(|a| a == flag).unwrap() + 1].clone()
    };

    let on = args_for(vec![("SYMPHONY_HARNESS".into(), "1".into())]);
    assert_eq!(at(&on, "--tools"), "", "{on:?}");
    let allowed = at(&on, "--allowedTools");
    for tool in ["read", "write", "edit", "glob", "grep", "shell"] {
        assert!(
            allowed.contains(&format!("mcp__symphony-context__{tool}")),
            "{allowed}"
        );
    }
    assert!(at(&on, "--append-system-prompt").contains("read, write, edit, glob, grep and shell"));
    // El broker recibe la marca para sumar sus herramientas.
    let mcp: Value = serde_json::from_str(&at(&on, "--mcp-config")).unwrap();
    assert_eq!(
        mcp["mcpServers"]["symphony-context"]["env"]["SYMPHONY_HARNESS"],
        "1"
    );

    let off = args_for(vec![]);
    assert!(
        !off.iter()
            .any(|a| a == "--tools" || a == "--append-system-prompt"),
        "{off:?}"
    );
}

#[test]
fn attachments_use_at_mentions_in_frame_attachments_without_extra_cli_flags() {
    use symphony_core::Attachment;

    let a = adapter();
    let img = Attachment::from_path("/tmp/captura.png");
    let doc = Attachment::from_path("/tmp/mi informe.pdf");
    let req = SpawnRequest {
        worktree: std::env::temp_dir(),
        model: "sonnet".into(),
        prompt: "revisa".into(),
        session_id: None,
        attachments: vec![img, doc],
        hook: None,
        env: Vec::new(),
    };

    let spec = a.spawn_spec(&req).unwrap();
    let args: Vec<String> = spec
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(!args.iter().any(|x| x.contains("captura.png")));
    assert!(!args.iter().any(|x| x.contains("informe.pdf")));

    let framed = a.frame_attachments("revisa", &req.attachments);
    assert!(framed.contains("@/tmp/captura.png (image/png)"), "{framed}");
    assert!(
        framed.contains("@\"/tmp/mi informe.pdf\" (application/pdf)"),
        "{framed}"
    );
    assert_eq!(a.frame_attachments("sin nada", &[]), "sin nada");

    // `resume_spec` tampoco agrega flags de archivo y `encode_user_message` envía las menciones `@`.
    let resume_args: Vec<String> = a
        .resume_spec(&ResumeRequest {
            spawn: req,
            cli_session_id: "prev-session".into(),
        })
        .unwrap()
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(!resume_args.iter().any(|x| x.contains("captura.png")));
    assert!(!resume_args.iter().any(|x| x.contains("informe.pdf")));

    let wire = a.encode_user_message(&framed).expect("stream-json activo");
    let v: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(v["message"]["content"].as_str(), Some(framed.as_str()));
}
