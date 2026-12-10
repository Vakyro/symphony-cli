//! Tests L2 de adjuntos de punta a punta con `fake-agent` y `server::serve` (P22.A3, ADR-0026 §1).
// Código de test: CONSTRAINTS C3 permite unwrap/expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use symphony_adapter_common::{
    AdapterError, AgentEvent, AuthStatus, Detection, ModelInfo, ProcessSpec, ProviderAdapter,
    ProviderError, ResumeRequest, SpawnRequest,
};
use symphony_core::{AgentId, Attachment, AttachmentKind, ContextMode, FailoverPolicy};
use symphony_daemon::attachments;
use symphony_daemon::bus::EventBus;
use symphony_daemon::providers;
use symphony_daemon::runtime::{CreateAgent, Execution, Runtime};
use symphony_daemon::server;
use symphony_object_store::ObjectStore;
use symphony_protocol::transport;
use symphony_protocol::{Message, Outcome, Request};
use symphony_store::Writer;
use symphony_testkit::FakeAdapter;
use tokio_util::sync::CancellationToken;

fn fake_agent() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let bin = PathBuf::from(env!("CARGO_BIN_EXE_symphonyd"))
                .with_file_name(format!("fake-agent{}", std::env::consts::EXE_SUFFIX));
            if !bin.is_file() {
                let ok = Command::new(env!("CARGO"))
                    .args([
                        "build",
                        "-q",
                        "-j",
                        "2",
                        "-p",
                        "symphony-testkit",
                        "--bin",
                        "fake-agent",
                    ])
                    .status()
                    .unwrap()
                    .success();
                assert!(ok, "no se pudo construir fake-agent");
            }
            symphony_testkit::pinned_bin(&bin)
        })
        .clone()
}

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

fn init_repo(repo: &Path) {
    std::fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "t@t"]);
    git(repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "demo\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "init"]);
}

/// Envuelve `FakeAdapter` para registrar cada `SpawnRequest`, `ResumeRequest`, prompt y mensaje
/// que le entrega el daemon sin perder la ejecución real de `fake-agent`.
struct RecordingAdapter {
    inner: FakeAdapter,
    spawns: Arc<Mutex<Vec<SpawnRequest>>>,
    resumes: Arc<Mutex<Vec<ResumeRequest>>>,
    prompts: Arc<Mutex<Vec<String>>>,
    user_messages: Arc<Mutex<Vec<String>>>,
}

impl RecordingAdapter {
    fn new(inner: FakeAdapter) -> Self {
        Self {
            inner,
            spawns: Arc::new(Mutex::new(Vec::new())),
            resumes: Arc::new(Mutex::new(Vec::new())),
            prompts: Arc::new(Mutex::new(Vec::new())),
            user_messages: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ProviderAdapter for RecordingAdapter {
    fn provider_id(&self) -> &'static str {
        self.inner.provider_id()
    }
    fn display_name(&self) -> &'static str {
        self.inner.display_name()
    }
    fn cli_name(&self) -> &'static str {
        self.inner.cli_name()
    }
    fn detect(&self) -> Result<Detection, AdapterError> {
        self.inner.detect()
    }
    fn auth_status(&self) -> AuthStatus {
        self.inner.auth_status()
    }
    fn list_models(&self) -> Vec<ModelInfo> {
        self.inner.list_models()
    }
    fn supports_hooks(&self) -> bool {
        self.inner.supports_hooks()
    }
    fn hooks_can_hold(&self) -> Option<bool> {
        self.inner.hooks_can_hold()
    }
    fn spawn_spec(&self, req: &SpawnRequest) -> Result<ProcessSpec, AdapterError> {
        self.spawns.lock().unwrap().push(req.clone());
        self.inner.spawn_spec(req)
    }
    fn resume_spec(&self, req: &ResumeRequest) -> Result<ProcessSpec, AdapterError> {
        self.resumes.lock().unwrap().push(req.clone());
        self.inner.resume_spec(req)
    }
    fn attach_spec(
        &self,
        cli_session_id: &str,
        model: &str,
        worktree: &Path,
    ) -> Result<ProcessSpec, AdapterError> {
        self.inner.attach_spec(cli_session_id, model, worktree)
    }
    fn encode_prompt(&self, prompt: &str) -> Vec<u8> {
        self.prompts.lock().unwrap().push(prompt.to_string());
        self.inner.encode_prompt(prompt)
    }
    fn close_stdin_after_prompt(&self) -> bool {
        self.inner.close_stdin_after_prompt()
    }
    fn encode_user_message(&self, text: &str) -> Option<Vec<u8>> {
        self.user_messages.lock().unwrap().push(text.to_string());
        self.inner.encode_user_message(text)
    }
    fn parse_stream_line(&self, line: &str) -> Vec<AgentEvent> {
        self.inner.parse_stream_line(line)
    }
    fn parse_stderr_line(&self, line: &str) -> Vec<AgentEvent> {
        self.inner.parse_stderr_line(line)
    }
    fn parse_hook(&self, payload: &Value) -> Vec<AgentEvent> {
        self.inner.parse_hook(payload)
    }
    fn parse_error(&self, text: &str) -> Option<ProviderError> {
        self.inner.parse_error(text)
    }
}

#[tokio::test]
async fn spawn_with_attachment_reaches_adapter_and_persists_blake3() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    init_repo(&repo);
    std::fs::create_dir_all(&home).unwrap();

    let script_path = dir.path().join("fake.toml");
    std::fs::write(
        &script_path,
        r#"
model = "fast"
[[step]]
kind = "say"
text = "vi tu imagen"
"#,
    )
    .unwrap();

    let db = home.join("symphony.db");
    let writer = Writer::start(&db).unwrap();
    let objects = ObjectStore::new(home.join("objects"));
    let recording = Arc::new(RecordingAdapter::new(FakeAdapter::new(
        fake_agent(),
        &script_path,
    )));
    let detected: Vec<Box<dyn ProviderAdapter>> =
        vec![Box::new(FakeAdapter::new(fake_agent(), &script_path))];
    providers::save(&writer.handle(), providers::detect_all(&detected), 1)
        .await
        .unwrap();

    let bus = EventBus::new(writer.handle(), 64, objects.clone());
    let runtime = Runtime::new(
        &home,
        writer.handle(),
        writer.reader().unwrap(),
        bus,
        vec![recording.clone()],
        None,
    );

    // Creamos una imagen real y la ingresamos como lo hace el daemon al recibir el IPC.
    let img_path = repo.join("captura.png");
    let img_bytes = b"\x89PNG\r\n\x1a\ndatos-l2-spawn";
    std::fs::write(&img_path, img_bytes).unwrap();
    let expected_hash = blake3::hash(img_bytes).to_hex().to_string();

    let prepared = attachments::ingest(
        &[PathBuf::from("captura.png")],
        Some(&repo),
        &writer.handle(),
        &objects,
    )
    .await
    .unwrap();
    assert_eq!(
        prepared[0].attachment.blake3.as_deref(),
        Some(expected_hash.as_str())
    );

    let created = runtime
        .create_agent_with_attachments(
            CreateAgent {
                project_root: repo.clone(),
                title: "Analiza la captura".into(),
                description: None,
                execution: Execution::Exact("fake/fast".into()),
                failover: FailoverPolicy::Any,
                context_mode: ContextMode::Balanced,
                priority: 0,
                chat: false,
                depends_on: Vec::new(),
                review: false,
                plan_only: false,
            },
            prepared,
        )
        .await
        .unwrap();

    runtime.wait_executors().await;
    writer.handle().flush().await.unwrap();

    // 1. El adapter recibió el adjunto en `SpawnRequest.attachments` con su `blake3`.
    let spawns = recording.spawns.lock().unwrap();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].attachments.len(), 1);
    let got = &spawns[0].attachments[0];
    assert_eq!(got.kind, AttachmentKind::Image);
    assert_eq!(got.mime, "image/png");
    assert_eq!(got.blake3.as_deref(), Some(expected_hash.as_str()));
    assert!(got.path.is_absolute());
    drop(spawns);

    // 2. `frame_attachments` incluyó la ruta en el prompt enviado por stdin a `fake-agent`.
    let prompts = recording.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0].contains("captura.png (image/png)"),
        "{}",
        prompts[0]
    );
    drop(prompts);

    // 3. El adjunto y su `blake3` quedaron persistidos en `message_attachments` con ref_count >= 1.
    let reader = writer.reader().unwrap();
    let saved = symphony_store::attachments::for_agent(&reader, created.agent_id).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].1.attachment.blake3.as_deref(),
        Some(expected_hash.as_str())
    );
    let ref_count: i64 = reader
        .query_row(
            "SELECT ref_count FROM blobs WHERE hash = ?1",
            [&expected_hash],
            |r| r.get(0),
        )
        .unwrap();
    assert!(ref_count >= 1, "ref_count={ref_count}");
    assert_eq!(objects.get(&expected_hash).unwrap(), img_bytes);

    writer.shutdown();
}

#[tokio::test]
async fn live_send_and_continue_session_deliver_and_persist_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    init_repo(&repo);
    std::fs::create_dir_all(&home).unwrap();

    // Mantenemos vivo al `fake-agent` brevemente para enviar un mensaje a media tarea por stdin.
    let script_path = dir.path().join("wait.toml");
    std::fs::write(
        &script_path,
        r#"
model = "fast"
[[step]]
kind = "sleep"
ms = 800
[[step]]
kind = "say"
text = "listo"
"#,
    )
    .unwrap();

    let db = home.join("symphony.db");
    let writer = Writer::start(&db).unwrap();
    let objects = ObjectStore::new(home.join("objects"));
    let recording = Arc::new(RecordingAdapter::new(FakeAdapter::new(
        fake_agent(),
        &script_path,
    )));
    let detected: Vec<Box<dyn ProviderAdapter>> =
        vec![Box::new(FakeAdapter::new(fake_agent(), &script_path))];
    providers::save(&writer.handle(), providers::detect_all(&detected), 1)
        .await
        .unwrap();

    let bus = EventBus::new(writer.handle(), 64, objects.clone());
    let runtime = Runtime::new(
        &home,
        writer.handle(),
        writer.reader().unwrap(),
        bus,
        vec![recording.clone()],
        None,
    );

    let created = runtime
        .create_agent(CreateAgent {
            project_root: repo.clone(),
            title: "Sesion viva".into(),
            description: None,
            execution: Execution::Exact("fake/fast".into()),
            failover: FailoverPolicy::Any,
            context_mode: ContextMode::Balanced,
            priority: 0,
            chat: false,
            depends_on: Vec::new(),
            review: false,
            plan_only: false,
        })
        .await
        .unwrap();

    // Mensaje a media tarea con adjunto sobre el executor vivo.
    let mid_file = repo.join("mid.png");
    let mid_bytes = b"\x89PNG\r\n\x1a\nmid-turn";
    std::fs::write(&mid_file, mid_bytes).unwrap();
    let mid_hash = blake3::hash(mid_bytes).to_hex().to_string();
    let mid_att = attachments::ingest(&[mid_file], None, &writer.handle(), &objects)
        .await
        .unwrap();
    runtime
        .send_message_with_attachments(created.agent_id, "mira esto", mid_att)
        .await
        .unwrap();

    runtime.wait_executors().await;

    // Ahora el turno terminó: retomamos la sesión con `continue_session_with_attachments`.
    let resume_file = repo.join("final.pdf");
    let resume_bytes = b"%PDF-1.4 resumen";
    std::fs::write(&resume_file, resume_bytes).unwrap();
    let resume_hash = blake3::hash(resume_bytes).to_hex().to_string();
    let resume_att = attachments::ingest(&[resume_file], None, &writer.handle(), &objects)
        .await
        .unwrap();

    std::fs::write(
        &script_path,
        r#"
model = "fast"
[[step]]
kind = "say"
text = "retomado"
"#,
    )
    .unwrap();

    runtime
        .continue_session_with_attachments(created.agent_id, "revisa el pdf", resume_att)
        .await
        .unwrap();
    runtime.wait_executors().await;
    writer.handle().flush().await.unwrap();

    // Verificar mensaje a media tarea.
    let user_msgs = recording.user_messages.lock().unwrap();
    assert_eq!(user_msgs.len(), 1);
    assert!(
        user_msgs[0].contains("mid.png (image/png)"),
        "{}",
        user_msgs[0]
    );
    drop(user_msgs);

    // Verificar `resume_spec` y su prompt enmarcado.
    let resumes = recording.resumes.lock().unwrap();
    assert_eq!(resumes.len(), 1);
    assert_eq!(resumes[0].spawn.attachments.len(), 1);
    assert_eq!(
        resumes[0].spawn.attachments[0].blake3.as_deref(),
        Some(resume_hash.as_str())
    );
    drop(resumes);

    let prompts = recording.prompts.lock().unwrap();
    assert!(
        prompts
            .last()
            .unwrap()
            .contains("final.pdf (application/pdf)"),
        "{prompts:?}"
    );
    drop(prompts);

    // Ambos hashes quedaron persistidos en `message_attachments`.
    let reader = writer.reader().unwrap();
    let saved = symphony_store::attachments::for_agent(&reader, created.agent_id).unwrap();
    let hashes: Vec<Option<String>> = saved
        .iter()
        .map(|(_, m)| m.attachment.blake3.clone())
        .collect();
    assert_eq!(hashes, vec![Some(mid_hash), Some(resume_hash)]);

    writer.shutdown();
}

async fn call_ipc(home: &Path, method: &str, params: Value) -> Outcome {
    let mut conn = transport::connect(home).await.expect("conectar");
    conn.send(&Message::Request(Request::new("t-att", method, params)))
        .await
        .unwrap();
    match conn.recv().await.unwrap() {
        Some(Message::Response(r)) => r.outcome,
        other => panic!("respuesta inesperada: {other:?}"),
    }
}

async fn wait_server(home: &Path) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while transport::connect(home).await.is_err() {
        assert!(Instant::now() < deadline, "el servidor IPC no arrancó");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn ipc_agent_create_agent_send_and_chat_send_handle_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    init_repo(&repo);
    std::fs::create_dir_all(&home).unwrap();

    // Arrancamos `server::serve` en proceso: prueba exactamente el código de esta compilación.
    let shutdown = CancellationToken::new();
    let serve_home = home.clone();
    let serve_shutdown = shutdown.clone();
    let server_task = tokio::spawn(async move { server::serve(&serve_home, serve_shutdown).await });
    wait_server(&home).await;

    // Sembramos un proveedor listo en la DB para que `DecideLater` no dependa de CLIs del host.
    let conn = rusqlite::Connection::open(home.join("symphony.db")).unwrap();
    conn.execute_batch(
        "INSERT OR REPLACE INTO providers
             (id, display_name, cli_name, adapter_mode, setup_state, enabled, hooks_supported, last_checked_at)
         VALUES ('anthropic', 'Claude', 'claude', 'CLI', 'READY', 1, 1, 1);",
    )
    .unwrap();
    drop(conn);

    let img = repo.join("foto.png");
    let img_bytes = b"\x89PNG\r\n\x1a\nipc-test";
    std::fs::write(&img, img_bytes).unwrap();
    let expected_hash = blake3::hash(img_bytes).to_hex().to_string();

    // 1. `agent.create` con objeto `Attachment` (y `DecideLater`).
    let att_obj = serde_json::to_value(Attachment::from_path(&img)).unwrap();
    let res = call_ipc(
        &home,
        "agent.create",
        json!({
            "title": "Tarea con adjunto",
            "project_root": repo.display().to_string(),
            "attachments": [att_obj],
        }),
    )
    .await;
    let Outcome::Ok(created) = res else {
        shutdown.cancel();
        let _ = server_task.await;
        panic!("agent.create falló: {res:?}");
    };
    let agent_id: AgentId = created["agent_id"].as_str().unwrap().parse().unwrap();

    // 2. `chat.send` con adjunto crea el agente de chat y guarda el blake3.
    let chat_res = call_ipc(
        &home,
        "chat.send",
        json!({
            "text": "Hola chat con imagen",
            "project_root": repo.display().to_string(),
            "attachments": ["foto.png"],
        }),
    )
    .await;
    let Outcome::Ok(chat_val) = chat_res else {
        shutdown.cancel();
        let _ = server_task.await;
        panic!("chat.send falló: {chat_res:?}");
    };
    let chat_id: AgentId = chat_val["agent_id"].as_str().unwrap().parse().unwrap();

    // 3. `agent.send` con archivo inexistente devuelve `invalid_attachment`.
    let err_res = call_ipc(
        &home,
        "agent.send",
        json!({
            "agent": agent_id.to_string(),
            "text": "mira",
            "attachments": [repo.join("inexistente.png").display().to_string()],
        }),
    )
    .await;
    let Outcome::Error(err) = err_res else {
        shutdown.cancel();
        let _ = server_task.await;
        panic!("debió fallar: {err_res:?}");
    };
    assert_eq!(err.code, "invalid_attachment");

    // 4. `agent.create` sin `attachments` sigue funcionando igual que antes.
    let plain = call_ipc(
        &home,
        "agent.create",
        json!({
            "title": "Tarea sin adjuntos",
            "project_root": repo.display().to_string(),
        }),
    )
    .await;
    assert!(matches!(plain, Outcome::Ok(_)), "{plain:?}");

    let _ = call_ipc(&home, "shutdown", json!({})).await;
    shutdown.cancel();
    let _ = server_task.await;

    // Verificar en SQLite que tanto `agent.create` como `chat.send` guardaron el blake3.
    let conn = symphony_store::open_reader(&home.join("symphony.db")).unwrap();
    let a_rows = symphony_store::attachments::for_agent(&conn, agent_id).unwrap();
    assert_eq!(a_rows.len(), 1);
    assert_eq!(
        a_rows[0].1.attachment.blake3.as_deref(),
        Some(expected_hash.as_str())
    );
    let c_rows = symphony_store::attachments::for_agent(&conn, chat_id).unwrap();
    assert_eq!(c_rows.len(), 1);
    assert_eq!(
        c_rows[0].1.attachment.blake3.as_deref(),
        Some(expected_hash.as_str())
    );
}
