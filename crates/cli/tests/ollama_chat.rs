//! Prueba de integración del puente `symphony ollama-chat` contra un servidor TCP falso en
//! loopback (P22.A1, ADR-0026 §3): streaming NDJSON chunked, imágenes en base64, persistencia
//! multi-turno en `--session` y errores 404 / OOM clasificados por `OllamaAdapter`.
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::Value;
use symphony_adapter_common::{AgentEvent, ProviderAdapter};
use symphony_adapter_ollama::OllamaAdapter;
use symphony_core::FailureType;

fn read_http_request(stream: &mut TcpStream) -> (String, Value) {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();

    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse::<usize>().unwrap();
        }
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body).unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    (request_line.trim().to_string(), json)
}

fn write_chunked_ndjson(stream: &mut TcpStream, lines: &[&str]) {
    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    for line in lines {
        let payload = format!("{line}\n");
        let chunk = format!("{:x}\r\n{}\r\n", payload.len(), payload);
        stream.write_all(chunk.as_bytes()).unwrap();
    }
    stream.write_all(b"0\r\n\r\n").unwrap();
    stream.flush().unwrap();
}

#[test]
fn puente_ollama_chat_streaming_imagenes_y_resume_contra_tcp_falso() {
    let dir = tempfile::tempdir().unwrap();
    let img_path = dir.path().join("muestra.png");
    let png_bytes = b"\x89PNG\r\n\x1a\nfalso";
    std::fs::write(&img_path, png_bytes).unwrap();
    let session_path = dir.path().join("sessions/chat-1.json");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_srv = Arc::clone(&recorded);

    let server = thread::spawn(move || {
        // Turno 1: streaming chunked en dos fragmentos + cierre con tokens.
        let (mut stream, _) = listener.accept().unwrap();
        let req1 = read_http_request(&mut stream);
        recorded_srv.lock().unwrap().push(req1);
        write_chunked_ndjson(
            &mut stream,
            &[
                r#"{"model":"gemma3:1b","message":{"role":"assistant","content":"Hola "},"done":false}"#,
                r#"{"model":"gemma3:1b","message":{"role":"assistant","content":"mundo"},"done":false}"#,
                r#"{"model":"gemma3:1b","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","prompt_eval_count":12,"eval_count":4}"#,
            ],
        );

        // Turno 2 (resume): debe llegar el historial completo.
        let (mut stream, _) = listener.accept().unwrap();
        let req2 = read_http_request(&mut stream);
        recorded_srv.lock().unwrap().push(req2);
        write_chunked_ndjson(
            &mut stream,
            &[
                r#"{"model":"gemma3:1b","message":{"role":"assistant","content":"Claro"},"done":false}"#,
                r#"{"model":"gemma3:1b","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","prompt_eval_count":25,"eval_count":2}"#,
            ],
        );
    });

    // Turno 1 con imagen adjunta y archivo de sesión.
    let mut child1 = Command::new(env!("CARGO_BIN_EXE_symphony"))
        .args(["ollama-chat", "--model", "gemma3:1b"])
        .arg("--image")
        .arg(&img_path)
        .arg("--session")
        .arg(&session_path)
        .args(["--host", &format!("http://{addr}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child1
        .stdin
        .take()
        .unwrap()
        .write_all(b"Describe la imagen")
        .unwrap();
    let out1 = child1.wait_with_output().unwrap();
    assert!(
        out1.status.success(),
        "turno 1 falló: {}",
        String::from_utf8_lossy(&out1.stderr)
    );

    let adapter = OllamaAdapter;
    let events1: Vec<AgentEvent> = String::from_utf8_lossy(&out1.stdout)
        .lines()
        .flat_map(|l| adapter.parse_stream_line(l))
        .collect();
    assert!(
        matches!(
            &events1[0],
            AgentEvent::SessionStarted { cli_session_id: Some(s), model: Some(m) }
                if s == &session_path.to_string_lossy() && m == "gemma3:1b"
        ),
        "{events1:?}"
    );
    assert!(events1.contains(&AgentEvent::AssistantDelta {
        text: "Hola ".into()
    }));
    assert!(events1.contains(&AgentEvent::AssistantDelta {
        text: "mundo".into()
    }));
    assert!(events1.contains(&AgentEvent::AssistantText {
        text: "Hola mundo".into()
    }));
    assert!(events1.contains(&AgentEvent::TurnUsage { context_tokens: 16 }));
    assert!(events1.contains(&AgentEvent::TurnFinished {
        last_message: Some("Hola mundo".into())
    }));

    // Turno 2: continúa con el mismo `--session`.
    let mut child2 = Command::new(env!("CARGO_BIN_EXE_symphony"))
        .args(["ollama-chat", "--model", "gemma3:1b"])
        .arg("--session")
        .arg(&session_path)
        .args(["--host", &format!("http://{addr}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child2
        .stdin
        .take()
        .unwrap()
        .write_all(b"Resume en una palabra")
        .unwrap();
    let out2 = child2.wait_with_output().unwrap();
    assert!(
        out2.status.success(),
        "turno 2 falló: {}",
        String::from_utf8_lossy(&out2.stderr)
    );

    server.join().unwrap();

    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].0, "POST /api/chat HTTP/1.1");
    assert_eq!(reqs[0].1["model"], "gemma3:1b");
    assert_eq!(reqs[0].1["stream"], true);
    let msgs1 = reqs[0].1["messages"].as_array().unwrap();
    assert_eq!(msgs1.len(), 1);
    assert_eq!(msgs1[0]["role"], "user");
    assert_eq!(msgs1[0]["content"], "Describe la imagen");
    let imgs1 = msgs1[0]["images"].as_array().unwrap();
    assert_eq!(imgs1.len(), 1);
    assert_eq!(
        imgs1[0].as_str().unwrap(),
        symphony_adapter_ollama::http::encode_image_base64(&img_path).unwrap()
    );

    // En el turno 2 viajó el historial completo (user 1, assistant 1, user 2).
    let msgs2 = reqs[1].1["messages"].as_array().unwrap();
    assert_eq!(msgs2.len(), 3);
    assert_eq!(msgs2[0]["role"], "user");
    assert_eq!(msgs2[1]["role"], "assistant");
    assert_eq!(msgs2[1]["content"], "Hola mundo");
    assert_eq!(msgs2[2]["role"], "user");
    assert_eq!(msgs2[2]["content"], "Resume en una palabra");

    // Y el archivo de sesión quedó con 4 mensajes persistidos.
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&session_path).unwrap()).unwrap();
    assert_eq!(saved["messages"].as_array().unwrap().len(), 4);
    assert_eq!(saved["messages"][3]["content"], "Claro");
}

#[test]
fn puente_ollama_chat_propaga_errores_404_y_sin_memoria() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        // Caso 1: modelo no descargado (404).
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        let body = r#"{"error":"model 'no-descargado:latest' not found"}"#;
        let resp = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();

        // Caso 2: sin memoria (500).
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        let body = r#"{"error":"model requires more system memory (12.4 GiB) than is available (6.2 GiB)"}"#;
        let resp = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let run_once = |model: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_symphony"))
            .args([
                "ollama-chat",
                "--model",
                model,
                "--host",
                &format!("http://{addr}"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"hola").unwrap();
        child.wait_with_output().unwrap()
    };

    let adapter = OllamaAdapter;

    let out_404 = run_once("no-descargado:latest");
    assert!(!out_404.status.success());
    let ev_404: Vec<AgentEvent> = String::from_utf8_lossy(&out_404.stdout)
        .lines()
        .flat_map(|l| adapter.parse_stream_line(l))
        .collect();
    assert!(
        matches!(
            &ev_404[..],
            [AgentEvent::ProviderError(e)] if e.failure_type == FailureType::ModelUnavailable
        ),
        "{ev_404:?}"
    );

    let out_oom = run_once("modelo-enorme:70b");
    assert!(!out_oom.status.success());
    let ev_oom: Vec<AgentEvent> = String::from_utf8_lossy(&out_oom.stdout)
        .lines()
        .flat_map(|l| adapter.parse_stream_line(l))
        .collect();
    assert!(
        matches!(
            &ev_oom[..],
            [AgentEvent::ProviderError(e)]
                if e.failure_type == FailureType::ProviderError
                && e.raw_code.as_deref() == Some("out_of_memory")
        ),
        "{ev_oom:?}"
    );

    server.join().unwrap();
}
