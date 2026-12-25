//! Pruebas L1 del adapter de Ollama (P22.A1, ADR-0026 §3) con fixtures grabados de Ollama local
//! (`gemma3:1b`) y un servidor TCP falso en loopback.
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use symphony_adapter_common::contract::{self, Fixtures};
use symphony_adapter_common::{
    AdapterError, AgentEvent, AuthStatus, HookCommand, ProviderAdapter, ResumeRequest, SpawnRequest,
};
use symphony_adapter_ollama::http::{OllamaHttpError, post_ndjson_stream};
use symphony_adapter_ollama::{
    OllamaAdapter, canonical_id, detect_at, fixtures_dir, list_models_at, parse_tags, parse_version,
};
use symphony_core::{Attachment, FailureType};

fn fixture_text(name: &str) -> String {
    std::fs::read_to_string(fixtures_dir().join(name)).unwrap()
}

fn fixture_lines(name: &str) -> Vec<String> {
    fixture_text(name)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect()
}

/// Lee la petición HTTP completa (cabeceras + `Content-Length`). En Windows, cerrar el socket con
/// bytes sin leer manda un RST y el cliente ve `ConnectionReset` en vez de la respuesta.
fn drain_request(stream: &mut std::net::TcpStream) {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if data.len() >= end + 4 + len {
                return;
            }
        }
        let n = stream.read(&mut buf).unwrap();
        if n == 0 {
            return;
        }
        data.extend_from_slice(&buf[..n]);
    }
}

fn names(events: &[AgentEvent]) -> Vec<&'static str> {
    events.iter().map(AgentEvent::type_name).collect()
}

fn args_of(spec: &symphony_adapter_common::ProcessSpec) -> Vec<String> {
    spec.args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

fn base_request(model: &str) -> SpawnRequest {
    SpawnRequest {
        worktree: std::env::temp_dir().join("symphony-wt-ollama"),
        model: model.into(),
        prompt: "explica este archivo".into(),
        session_id: Some("ses-001".into()),
        attachments: Vec::new(),
        hook: Some(HookCommand {
            program: PathBuf::from("/usr/local/bin/symphony"),
            args: vec!["hook".into(), "emit".into()],
        }),
        env: vec![
            ("SYMPHONY_AGENT_ID".into(), "agent-ollama".into()),
            ("SYMPHONY_HOME".into(), "/tmp/symphony-home".into()),
            ("SYMPHONY_MCP_EXTRA".into(), "[]".into()),
        ],
    }
}

#[test]
fn passes_the_contract_suite_with_real_fixtures() {
    let mut stream = Vec::new();
    let chat = fixture_lines("chat-stream.jsonl");
    assert_eq!(chat.len(), 3);
    stream.push((chat[0].clone(), vec!["AssistantDelta"]));
    stream.push((chat[1].clone(), vec!["AssistantDelta"]));
    stream.push((chat[2].clone(), vec!["TurnUsage", "TurnFinished"]));
    stream.push((
        fixture_lines("error-404.jsonl").remove(0),
        vec!["ProviderError"],
    ));
    stream.push((
        fixture_lines("error-oom.jsonl").remove(0),
        vec!["ProviderError"],
    ));

    let fixtures = Fixtures {
        stream,
        hooks: vec![],
        errors: vec![
            (
                "HTTP 404: model 'no-existe:latest' not found".into(),
                FailureType::ModelUnavailable,
            ),
            (
                "model requires more system memory (12.4 GiB) than is available (6.2 GiB)".into(),
                FailureType::ProviderError,
            ),
            (
                "no se pudo conectar con Ollama: connection refused (Authorization: Bearer sk-secret-12345678901234567890)".into(),
                FailureType::Network,
            ),
        ],
    };

    let failures = contract::check(&OllamaAdapter, &fixtures);
    assert!(
        failures.is_empty(),
        "fallas del contrato:\n{}",
        failures.join("\n")
    );
}

#[test]
fn parse_stream_line_extrae_deltas_texto_final_tokens_y_sesion() {
    let a = OllamaAdapter;

    let session_line =
        r#"{"type":"symphony_session","session":"/tmp/s1.json","model":"gemma3:1b"}"#;
    assert_eq!(
        a.parse_stream_line(session_line),
        vec![AgentEvent::SessionStarted {
            cli_session_id: Some("/tmp/s1.json".into()),
            model: Some("gemma3:1b".into()),
        }]
    );

    let chat = fixture_lines("chat-stream.jsonl");
    assert_eq!(
        a.parse_stream_line(&chat[0]),
        vec![AgentEvent::AssistantDelta {
            text: "Listo".into()
        }]
    );
    assert_eq!(
        a.parse_stream_line(&chat[1]),
        vec![AgentEvent::AssistantDelta { text: ".".into() }]
    );
    // El fixture real trae `prompt_eval_count: 17` y `eval_count: 3` -> 20 tokens.
    assert_eq!(
        a.parse_stream_line(&chat[2]),
        vec![
            AgentEvent::TurnUsage { context_tokens: 20 },
            AgentEvent::TurnFinished { last_message: None },
        ]
    );

    // Cuando `ollama-chat` completa `message.content` en la línea `done: true`,
    // se emite `AssistantText` (que persiste en SQLite) además de uso y cierre de turno.
    let enriched = r#"{"model":"gemma3:1b","message":{"role":"assistant","content":"Listo."},"done":true,"prompt_eval_count":17,"eval_count":3}"#;
    assert_eq!(
        a.parse_stream_line(enriched),
        vec![
            AgentEvent::AssistantText {
                text: "Listo.".into()
            },
            AgentEvent::TurnUsage { context_tokens: 20 },
            AgentEvent::TurnFinished {
                last_message: Some("Listo.".into()),
            },
        ]
    );
}

#[test]
fn parse_error_clasifica_404_y_sin_memoria() {
    let a = OllamaAdapter;

    let ev_404 = a.parse_stream_line(&fixture_lines("error-404.jsonl")[0]);
    assert!(
        matches!(
            &ev_404[..],
            [AgentEvent::ProviderError(e)]
                if e.failure_type == FailureType::ModelUnavailable
                && e.raw_code.as_deref() == Some("model_not_found")
                && !e.transient
        ),
        "{ev_404:?}"
    );

    let ev_oom = a.parse_stream_line(&fixture_lines("error-oom.jsonl")[0]);
    assert!(
        matches!(
            &ev_oom[..],
            [AgentEvent::ProviderError(e)]
                if e.failure_type == FailureType::ProviderError
                && e.raw_code.as_deref() == Some("out_of_memory")
                && !e.transient
        ),
        "{ev_oom:?}"
    );

    // Un error 404 reportado con campo `status` también se clasifica como ModelUnavailable.
    let ev_status = a.parse_stream_line(r#"{"error":"not found","status":404}"#);
    assert_eq!(names(&ev_status), ["ProviderError"]);
    assert!(matches!(
        &ev_status[0],
        AgentEvent::ProviderError(e) if e.failure_type == FailureType::ModelUnavailable
    ));
}

#[test]
fn parse_tags_y_version_leen_fixtures_reales() {
    let ver = parse_version(fixture_text("version.json").as_bytes());
    assert_eq!(ver.as_deref(), Some("0.40.21"));

    let models = parse_tags(fixture_text("tags.json").as_bytes());
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "ollama/gemma3:1b");
    assert_eq!(models[0].cli_model_id, "gemma3:1b");
    assert_eq!(models[0].display_name, "Ollama · gemma3:1b");

    assert_eq!(
        canonical_id("hf.co/user/model:q4"),
        "ollama/hf.co:user:model:q4"
    );
    assert_eq!(OllamaAdapter.auth_status(), AuthStatus::Ok);
}

#[test]
fn detect_y_list_models_contra_servidor_tcp_loopback() {
    let version_body = fixture_text("version.json");
    let tags_body = fixture_text("tags.json");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let body = if req.starts_with("GET /api/version ") {
                version_body.as_str()
            } else if req.starts_with("GET /api/tags ") {
                tags_body.as_str()
            } else {
                ""
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let detected = detect_at(addr).unwrap();
    assert_eq!(detected.version, "0.40.21");

    let models = list_models_at(addr);
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "ollama/gemma3:1b");

    server.join().unwrap();

    // Sin servidor escuchando en ese puerto: `detect_at` devuelve `NotInstalled` y `list_models_at` vacío.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_addr = closed.local_addr().unwrap();
    drop(closed);
    assert!(matches!(
        detect_at(dead_addr),
        Err(AdapterError::NotInstalled(name)) if name == "ollama"
    ));
    assert!(list_models_at(dead_addr).is_empty());
}

#[test]
fn post_ndjson_stream_decodifica_chunked_partido_y_errores_http() {
    let lines_src = fixture_lines("chat-stream.jsonl");
    let full = format!("{}\n", lines_src.join("\n"));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        // 1. Respuesta chunked cortada a mitad de una línea JSON.
        let (mut stream, _) = listener.accept().unwrap();
        drain_request(&mut stream);
        let split_at = full.len() / 2;
        let part1 = &full.as_bytes()[..split_at];
        let part2 = &full.as_bytes()[split_at..];
        let mut resp = Vec::new();
        resp.extend_from_slice(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        resp.extend_from_slice(format!("{:x}\r\n", part1.len()).as_bytes());
        resp.extend_from_slice(part1);
        resp.extend_from_slice(b"\r\n");
        resp.extend_from_slice(format!("{:x}\r\n", part2.len()).as_bytes());
        resp.extend_from_slice(part2);
        resp.extend_from_slice(b"\r\n0\r\n\r\n");
        stream.write_all(&resp).unwrap();

        // 2. Respuesta 404 con cuerpo JSON de error.
        let (mut stream, _) = listener.accept().unwrap();
        drain_request(&mut stream);
        let err_body = r#"{"error":"model 'x:latest' not found"}"#;
        let resp = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            err_body.len(),
            err_body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let mut received = Vec::new();
    post_ndjson_stream(
        addr,
        "/api/chat",
        br#"{"model":"gemma3:1b","messages":[],"stream":true}"#,
        Duration::from_secs(2),
        Duration::from_secs(5),
        |line| {
            received.push(line.to_string());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(received, lines_src);

    let err = post_ndjson_stream(
        addr,
        "/api/chat",
        br#"{"model":"x:latest","messages":[],"stream":true}"#,
        Duration::from_secs(2),
        Duration::from_secs(5),
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            OllamaHttpError::HttpStatus { status: 404, ref body } if body.contains("not found")
        ),
        "{err:?}"
    );

    server.join().unwrap();
}

#[test]
fn spawn_resume_y_frame_attachments_manejan_imagenes_y_documentos() {
    let a = OllamaAdapter;
    let mut req = base_request("gemma3:1b");
    req.attachments = vec![
        Attachment::from_path("/tmp/diagrama.png"),
        Attachment::from_path("/tmp/notas.pdf"),
        Attachment::from_path("/tmp/foto.webp"),
    ];

    let spec = a.spawn_spec(&req).unwrap();
    assert_eq!(spec.program, PathBuf::from("/usr/local/bin/symphony"));
    assert!(spec.stdin);
    let args = args_of(&spec);
    assert_eq!(args[0], "ollama-chat");
    assert_eq!(&args[1..3], ["--model", "gemma3:1b"]);
    assert!(
        args.windows(2)
            .any(|w| w == ["--image", "/tmp/diagrama.png"])
    );
    assert!(args.windows(2).any(|w| w == ["--image", "/tmp/foto.webp"]));
    assert!(!args.iter().any(|x| x.contains("notas.pdf")));

    let session_arg = args
        .windows(2)
        .find(|w| w[0] == "--session")
        .map(|w| w[1].clone())
        .expect("debe pasar --session");
    assert!(session_arg.ends_with("ses-001.json"), "{session_arg}");
    assert!(
        !session_arg.contains("symphony-wt-ollama"),
        "la sesión nunca debe escribirse dentro del worktree: {session_arg}"
    );
    assert!(
        !spec.env.iter().any(|(k, _)| k == "SYMPHONY_MCP_EXTRA"),
        "las variables internas no se propagan"
    );

    // `frame_attachments` excluye imágenes nativas y cita documentos con `attachments_as_text`.
    let framed = a.frame_attachments("analiza", &req.attachments);
    assert!(framed.contains("notas.pdf (application/pdf)"), "{framed}");
    assert!(!framed.contains("diagrama.png"), "{framed}");
    assert!(!framed.contains("foto.webp"), "{framed}");

    // Si solo hay imágenes, el texto del prompt queda intacto.
    let only_images = [Attachment::from_path("/tmp/diagrama.png")];
    assert_eq!(a.frame_attachments("solo foto", &only_images), "solo foto");

    // `resume_spec` reutiliza la ruta de sesión guardada en `cli_session_id` y mantiene `--image`.
    let resume = a
        .resume_spec(&ResumeRequest {
            spawn: req,
            cli_session_id: "/tmp/symphony-home/ollama-sessions/ses-001.json".into(),
        })
        .unwrap();
    let rargs = args_of(&resume);
    assert!(
        rargs
            .windows(2)
            .any(|w| w == ["--image", "/tmp/diagrama.png"]),
        "{rargs:?}"
    );
    assert!(
        rargs.windows(2).any(|w| w == ["--image", "/tmp/foto.webp"]),
        "{rargs:?}"
    );
    assert!(!rargs.iter().any(|x| x.contains("notas.pdf")));
    assert!(rargs.windows(2).any(|w| w
        == [
            "--session",
            "/tmp/symphony-home/ollama-sessions/ses-001.json"
        ]));
}
