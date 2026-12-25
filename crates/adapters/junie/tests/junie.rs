//! Pruebas L1 del adapter de Junie (P22.A2, ADR-0026) contra fixtures reales
//! (`fixtures/junie/`, Junie 26.12.1 / 4289.3) y la suite de contrato.
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use symphony_adapter_common::contract::{self, Fixtures};
use symphony_adapter_common::{
    AgentEvent, AuthStatus, ENV_LEAN, ENV_MCP_EXTRA, ENV_PLUGIN_DIR, ProviderAdapter,
    ResumeRequest, SpawnRequest, ToolKind,
};
use symphony_adapter_junie::{
    JunieAdapter, JunieClient, canonical_id, find_in_data_dir, fixtures_dir, parse_models,
    parse_version_output, version_from_install,
};
use symphony_core::{Attachment, FailureType};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "symphony-junie-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn client() -> JunieClient {
    JunieClient {
        binary: Some(std::env::current_exe().unwrap()),
        models_cache: Some(std::env::temp_dir().join("symphony-test-junie-models-unused.json")),
        data_dir: None,
    }
}

fn read_fixture(name: &str) -> String {
    std::fs::read_to_string(fixtures_dir().join(name)).unwrap()
}

fn lines(file: &str) -> Vec<String> {
    read_fixture(file)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect()
}

fn request(model: &str) -> SpawnRequest {
    SpawnRequest {
        worktree: std::env::temp_dir(),
        model: model.into(),
        prompt: "hola".into(),
        session_id: Some("00000000-0000-4000-8000-000000000000".into()),
        attachments: Vec::new(),
        hook: None,
        env: vec![("SYMPHONY_AGENT_ID".into(), "a1".into())],
    }
}

fn args(spec: &symphony_adapter_common::ProcessSpec) -> Vec<String> {
    spec.args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

fn names(events: &[AgentEvent]) -> Vec<&'static str> {
    events.iter().map(AgentEvent::type_name).collect()
}

fn fixtures() -> Fixtures {
    let stream_lines = lines("stream.jsonl");
    let want = [
        vec!["AgentStarted"],
        vec![],
        vec!["AssistantText", "TurnUsage", "TurnFinished"],
    ];
    let stream = stream_lines.into_iter().zip(want).collect();

    let model_err = lines("error-modelo.txt").remove(1);
    let input_err = lines("error-input.txt").remove(1);

    Fixtures {
        stream,
        hooks: vec![],
        errors: vec![
            (model_err, FailureType::ModelUnavailable),
            (input_err, FailureType::ProviderError),
            // Categorías documentadas de StopFailure y respuestas HTTP estándar.
            (
                "rate_limit: HTTP 429 too many requests, try again in 30s".into(),
                FailureType::TempRateLimit,
            ),
            (
                "billing_error: insufficient credits on account".into(),
                FailureType::AccountLimit,
            ),
            (
                "Daily quota exceeded for current plan".into(),
                FailureType::DailyQuota,
            ),
            (
                "authentication_failed: 401 Unauthorized (Authorization: Bearer sk-AAAAAAAAAAAAAAAAAAAAAAAA)"
                    .into(),
                FailureType::Auth,
            ),
            (
                "max_output_tokens exceeded for turn".into(),
                FailureType::ModelLimit,
            ),
            (
                "server_error: HTTP 503 service unavailable".into(),
                FailureType::ProviderError,
            ),
        ],
    }
}

#[test]
fn passes_the_contract_suite_with_real_fixtures() {
    let f = fixtures();
    assert_eq!(f.stream.len(), 3);
    let failures = contract::check(&client(), &f);
    assert!(
        failures.is_empty(),
        "fallas del contrato:\n{}",
        failures.join("\n")
    );
}

#[test]
fn stream_fixture_extracts_session_text_usage_and_turn_finish() {
    let a = client();
    let stream = lines("stream.jsonl");

    // 1. Primera línea: sessionId asignado por Junie.
    assert!(matches!(
        &a.parse_stream_line(&stream[0])[..],
        [AgentEvent::SessionStarted {
            cli_session_id: Some(id),
            model: None,
        }] if id == "session-261209-204149-4k2m"
    ));

    // 2. Paso TASK RESULT: se ignora para no duplicar result.result.
    assert!(a.parse_stream_line(&stream[1]).is_empty());

    // 3. Resultado final: texto, uso acumulado (2303 + 10037 + 14621 = 26961) y fin de turno.
    let ev = a.parse_stream_line(&stream[2]);
    assert_eq!(names(&ev), ["AssistantText", "TurnUsage", "TurnFinished"]);
    assert!(matches!(
        &ev[0],
        AgentEvent::AssistantText { text } if text.starts_with("ok\n")
    ));
    assert!(matches!(
        ev[1],
        AgentEvent::TurnUsage {
            context_tokens: 26_961
        }
    ));
    assert!(matches!(
        &ev[2],
        AgentEvent::TurnFinished { last_message: Some(msg) } if msg.starts_with("ok\n")
    ));
}

#[test]
fn intermediate_steps_and_result_changes_emit_tool_and_file_events() {
    let a = client();

    let cmd_step = json!({
        "type": "step",
        "name": "Run terminal command",
        "details": "cargo test -p symphony-adapter-junie"
    });
    let ev = a.parse_stream_line(&cmd_step.to_string());
    assert_eq!(names(&ev), ["CommandRequested", "CommandFinished"]);
    assert!(matches!(
        &ev[0],
        AgentEvent::ToolRequested {
            kind: ToolKind::Command,
            command: Some(cmd),
            ..
        } if cmd == "cargo test -p symphony-adapter-junie"
    ));
    assert!(matches!(ev[1], AgentEvent::ToolFinished { ok: true, .. }));

    let failed_step = json!({
        "type": "step",
        "name": "Edit file",
        "path": "src/lib.rs",
        "status": "failed"
    });
    let ev = a.parse_stream_line(&failed_step.to_string());
    assert_eq!(names(&ev), ["ToolRequested", "ToolFinished"]);
    assert!(matches!(ev[1], AgentEvent::ToolFinished { ok: false, .. }));

    let result_with_changes = json!({
        "type": "result",
        "result": "Actualicé dos archivos.",
        "changes": ["src/a.rs", { "path": "src/b.rs" }],
        "llmUsage": [{ "inputTokens": 100, "cacheInputTokens": 50, "cacheCreateTokens": 25 }],
        "status": "completed"
    });
    let ev = a.parse_stream_line(&result_with_changes.to_string());
    assert_eq!(
        names(&ev),
        [
            "AssistantText",
            "FileModified",
            "FileModified",
            "TurnUsage",
            "TurnFinished"
        ]
    );
    assert!(matches!(
        &ev[1],
        AgentEvent::FileModified { path: Some(p), .. } if p == "src/a.rs"
    ));
    assert!(matches!(
        &ev[2],
        AgentEvent::FileModified { path: Some(p), .. } if p == "src/b.rs"
    ));
    assert!(matches!(
        ev[3],
        AgentEvent::TurnUsage {
            context_tokens: 175
        }
    ));
}

#[test]
fn stream_and_result_errors_are_never_lost_and_preserve_retry_after() {
    let a = client();

    let failed_result = json!({
        "type": "result",
        "status": "failed",
        "error": "rate_limit: too many requests, try again in 30s"
    });
    let ev = a.parse_stream_line(&failed_result.to_string());
    assert!(matches!(
        &ev[..],
        [AgentEvent::ProviderError(e)] if e.failure_type == FailureType::TempRateLimit
            && e.transient
            && e.retry_after_ms == Some(30_000)
    ));

    let unknown_result = json!({
        "type": "result",
        "status": "error",
        "error": "fallo interno no catalogado"
    });
    let ev = a.parse_stream_line(&unknown_result.to_string());
    assert!(matches!(
        &ev[..],
        [AgentEvent::ProviderError(e)] if e.failure_type == FailureType::ProviderError
            && e.message.contains("fallo interno no catalogado")
    ));

    let stream_err = json!({
        "type": "error",
        "code": "rate_limit",
        "message": "HTTP 429 rate limit exceeded, quota per minute",
        "retryAfterMs": 45_000
    });
    let ev = a.parse_stream_line(&stream_err.to_string());
    assert!(matches!(
        &ev[..],
        [AgentEvent::ProviderError(e)] if e.failure_type == FailureType::TempRateLimit
            && e.transient
            && e.retry_after_ms == Some(45_000)
    ));
}

#[test]
fn stderr_ignores_startup_banner_and_classifies_real_error_fixtures() {
    let a = client();

    let model_lines = lines("error-modelo.txt");
    assert!(
        a.parse_stderr_line(&model_lines[0]).is_empty(),
        "la línea del archivo de log no es un error"
    );
    let ev = a.parse_stderr_line(&model_lines[1]);
    assert!(matches!(
        &ev[..],
        [AgentEvent::ProviderError(e)] if e.failure_type == FailureType::ModelUnavailable
            && e.message.contains("modelo-inexistente-xyz")
    ));
    for extra in &model_lines[2..] {
        assert!(a.parse_stderr_line(extra).is_empty(), "{extra}");
    }

    let input_lines = lines("error-input.txt");
    assert!(a.parse_stderr_line(&input_lines[0]).is_empty());
    let ev = a.parse_stderr_line(&input_lines[1]);
    assert!(matches!(
        &ev[..],
        [AgentEvent::ProviderError(e)] if e.failure_type == FailureType::ProviderError
            && e.raw_code.as_deref() == Some("invalid_input")
    ));

    let generic_fail = a.parse_stderr_line("Junie failed with the message: unexpected crash");
    assert!(matches!(
        &generic_fail[..],
        [AgentEvent::ProviderError(e)] if e.failure_type == FailureType::ProviderError
    ));
}

#[test]
fn spawn_resume_attach_and_prompt_encoding_follow_headless_contract() {
    let a = client();
    let mut req = request("junie-lite");
    req.env.push((ENV_MCP_EXTRA.into(), "[]".into()));
    req.env.push((ENV_PLUGIN_DIR.into(), "/tmp/plugin".into()));
    req.env.push((ENV_LEAN.into(), "1".into()));

    let spec = a.spawn_spec(&req).unwrap();
    let spawn_args = args(&spec);
    assert_eq!(
        spawn_args,
        [
            "--skip-update-check",
            "--disable-plan-mode",
            "--input-format=json",
            "--output-format=json-stream",
            &format!("--project={}", req.worktree.display()),
            "--model=junie-lite",
        ]
    );
    assert!(spec.stdin);
    assert_eq!(spec.cwd.as_deref(), Some(req.worktree.as_path()));
    assert!(
        spec.env
            .iter()
            .any(|(k, v)| k == "SYMPHONY_AGENT_ID" && v == "a1")
    );
    assert!(!spec.env.iter().any(|(k, _)| k == ENV_MCP_EXTRA));
    assert!(!spec.env.iter().any(|(k, _)| k == ENV_PLUGIN_DIR));
    assert!(!spec.env.iter().any(|(k, _)| k == ENV_LEAN));

    // Modelo `default` no pasa `--model`.
    let default_args = args(&a.spawn_spec(&request("default")).unwrap());
    assert!(!default_args.iter().any(|x| x.starts_with("--model=")));

    // Resume agrega `--session-id=<id>` y rechaza ids vacíos.
    let resume = args(
        &a.resume_spec(&ResumeRequest {
            spawn: request("junie-lite"),
            cli_session_id: "session-261209-204149-4k2m".into(),
        })
        .unwrap(),
    );
    assert_eq!(
        resume.last().map(String::as_str),
        Some("--session-id=session-261209-204149-4k2m")
    );
    assert!(
        a.resume_spec(&ResumeRequest {
            spawn: request("junie-lite"),
            cli_session_id: "   ".into(),
        })
        .is_err()
    );

    // Attach abre sesión interactiva con `--resume`.
    let wt = std::env::temp_dir();
    let attach_default = a.attach_spec("session-1", "default", &wt).unwrap();
    assert_eq!(
        args(&attach_default),
        [
            "--session-id=session-1",
            "--resume",
            &format!("--project={}", wt.display()),
        ]
    );
    let attach_model = a.attach_spec("session-1", "junie-lite", &wt).unwrap();
    assert_eq!(
        args(&attach_model),
        [
            "--session-id=session-1",
            "--resume",
            &format!("--project={}", wt.display()),
            "--model=junie-lite",
        ]
    );
    assert!(a.attach_spec("", "default", &wt).is_err());

    // El prompt por stdin es un objeto JSON válido con `task`, preservando saltos y Unicode.
    let raw_prompt = "línea 1\n\"comillas\" y áéíóú";
    let encoded = a.encode_prompt(raw_prompt);
    let parsed: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(parsed, json!({ "task": raw_prompt }));

    assert!(a.close_stdin_after_prompt());
    assert!(a.encode_user_message("hola").is_none());
    assert!(!a.supports_hooks());
    assert_eq!(a.hooks_can_hold(), None);
    assert_eq!(a.auth_status(), AuthStatus::Unknown);
}

#[test]
fn attachments_use_default_text_framing() {
    let a = client();
    assert_eq!(a.frame_attachments("revisa", &[]), "revisa");
    let attachments = [
        Attachment::from_path("captura.png"),
        Attachment::from_path("informe.pdf"),
    ];
    let framed = a.frame_attachments("revisa esto", &attachments);
    assert!(framed.starts_with("revisa esto\n\n"));
    assert!(framed.contains("captura.png (image/png)"));
    assert!(framed.contains("informe.pdf (application/pdf)"));
}

#[test]
fn list_models_parses_real_fixture_and_always_keeps_default_and_junie_lite() {
    let json_text = read_fixture("list-models.json");
    let parsed = parse_models(&json_text);
    let ids: Vec<&str> = parsed.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "junie/gemini-3-flash-preview",
            "junie/claude-sonnet-5-5",
            "junie/gpt-6.1-terra",
            "junie/junie-lite",
        ]
    );
    assert_eq!(parsed[3].cli_model_id, "junie-lite");
    assert_eq!(parsed[3].display_name, "Junie · Junie Lite");

    assert_eq!(canonical_id("junie-lite"), "junie/junie-lite");
    assert_eq!(canonical_id("junie/junie-lite"), "junie/junie-lite");
    assert_eq!(canonical_id("openai/gpt-6"), "junie/openai:gpt-6");

    // Sin caché ni binario válido, siempre devuelve `default` y el respaldo `junie-lite`.
    let dir = TempDir::new("models");
    let cache = dir.path().join("cache/junie-models.json");
    let missing = JunieClient {
        binary: Some("no-existe-junie".into()),
        models_cache: Some(cache.clone()),
        data_dir: None,
    };
    let fallback_ids: Vec<_> = missing.list_models().into_iter().map(|m| m.id).collect();
    assert_eq!(fallback_ids, ["junie/default", "junie/junie-lite"]);

    // Con caché poblada a partir del fixture real no duplica `junie-lite`.
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(&cache, &json_text).unwrap();
    let cached_ids: Vec<_> = missing.list_models().into_iter().map(|m| m.id).collect();
    assert_eq!(
        cached_ids,
        [
            "junie/default",
            "junie/gemini-3-flash-preview",
            "junie/claude-sonnet-5-5",
            "junie/gpt-6.1-terra",
            "junie/junie-lite",
        ]
    );
}

#[test]
fn finished_background_list_models_is_promoted_and_invalid_tmp_is_dropped() {
    let d = TempDir::new("bg-cache");
    let cache = d.path().join("junie-models.json");
    let tmp = cache.with_extension("tmp");
    let a = JunieClient {
        binary: Some("no-existe-junie".into()),
        models_cache: Some(cache.clone()),
        data_dir: None,
    };
    let age = |p: &std::path::Path, secs: u64| {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    };

    // Un `.tmp` reciente todavía podría estar escribiéndose: no se promueve aún.
    let fixture = read_fixture("list-models.json");
    std::fs::write(&tmp, &fixture).unwrap();
    assert_eq!(a.list_models().len(), 2);
    assert!(tmp.exists() && !cache.exists());

    // Al pasar el settle time se promueve al caché definitivo.
    age(&tmp, 120);
    assert_eq!(a.list_models().len(), 5);
    assert!(cache.exists() && !tmp.exists());

    // Un `.tmp` corrupto se descarta sin pisar el caché válido.
    std::fs::write(&tmp, "no es json").unwrap();
    age(&tmp, 120);
    assert_eq!(a.list_models().len(), 5);
    assert!(!tmp.exists());
}

#[test]
fn install_discovery_and_version_detection_avoid_spawning_jvm() {
    let d = TempDir::new("install");
    let ver_dir = d.path().join("versions/4289.3/junie");
    std::fs::create_dir_all(&ver_dir).unwrap();
    let exe = ver_dir.join(format!("junie{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&exe, b"bin").unwrap();
    std::fs::write(d.path().join("current"), "4289.3\n").unwrap();

    assert_eq!(find_in_data_dir(d.path()).as_deref(), Some(exe.as_path()));
    assert_eq!(version_from_install(&exe).as_deref(), Some("4289.3"));

    let detected = JunieClient {
        binary: None,
        models_cache: None,
        data_dir: Some(d.path().to_path_buf()),
    }
    .detect()
    .unwrap();
    assert_eq!(detected.cli_path, exe);
    assert_eq!(detected.version, "4289.3");

    // Path traversal en `current` debe ser rechazado.
    std::fs::write(d.path().join("current"), "../otro").unwrap();
    assert_eq!(find_in_data_dir(d.path()), None);

    assert_eq!(
        parse_version_output("Junie version: 26.12.1 (4289.3)\n").as_deref(),
        Some("26.12.1 (4289.3)")
    );
    assert_eq!(parse_version_output("   \n"), None);
}

#[test]
fn unit_struct_junie_adapter_delegates_pure_methods() {
    let a = JunieAdapter;
    assert_eq!(a.provider_id(), "junie");
    assert_eq!(a.display_name(), "Junie");
    assert_eq!(a.cli_name(), "junie");
    assert_eq!(a.auth_status(), AuthStatus::Unknown);
    assert!(!a.supports_hooks());
    assert!(a.close_stdin_after_prompt());
    assert!(a.encode_user_message("hola").is_none());

    let stream = lines("stream.jsonl");
    assert_eq!(names(&a.parse_stream_line(&stream[0])), ["AgentStarted"]);
    assert!(a.parse_error("Invalid model: xyz").is_some());
    assert_eq!(
        serde_json::from_slice::<Value>(&a.encode_prompt("ok")).unwrap(),
        json!({ "task": "ok" })
    );
    assert!(
        a.frame_attachments("mira", &[Attachment::from_path("a.png")])
            .contains("a.png (image/png)")
    );
}

#[test]
fn attachments_use_default_framing_for_image_and_document() {
    let a = client();
    let mut req = request("junie-lite");
    req.attachments = vec![
        Attachment::from_path("/tmp/foto.png"),
        Attachment::from_path("/tmp/guia.pdf"),
    ];
    let spec = a.spawn_spec(&req).unwrap();
    let args: Vec<String> = spec
        .args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(!args.iter().any(|x| x.contains("foto.png")));
    assert!(!args.iter().any(|x| x.contains("guia.pdf")));

    let framed = a.frame_attachments("analiza", &req.attachments);
    assert!(framed.contains("foto.png (image/png)"), "{framed}");
    assert!(framed.contains("guia.pdf (application/pdf)"), "{framed}");
}
