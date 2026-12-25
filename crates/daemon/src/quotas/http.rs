//! Transporte HTTPS vía `curl` del sistema y ejecución acotada de procesos (P22.A4).
//!
//! `deny.toml` prohíbe clientes HTTP de red en el workspace (`reqwest`, `ureq`, `hyper`).
//! Para las consultas de solo lectura de cuotas reales usamos el binario `curl` del sistema
//! (incluido en Windows 10+, macOS y Linux), pasando los encabezados sensibles por `stdin`
//! (`--config -`) para que ningún token aparezca en los argumentos del proceso ni en logs.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Tiempo máximo para una consulta HTTPS de cuota.
const CURL_TIMEOUT_SECS: u64 = 5;
/// Tiempo máximo para procesos locales (`gh auth token`, `agy usage --json`).
const CMD_POLL_MS: u64 = 25;

/// Resultado de ejecutar un proceso con tope de tiempo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Construye el bloque `--config -` de `curl` con los encabezados a enviar por `stdin`.
/// Rechaza saltos de línea o caracteres nulos para evitar inyección de directivas.
pub fn build_curl_config(headers: &[(&str, &str)]) -> Option<String> {
    let mut cfg = String::new();
    for (name, value) in headers {
        if name.is_empty()
            || name.contains(['\r', '\n', '\0', ':'])
            || value.contains(['\r', '\n', '\0'])
        {
            return None;
        }
        let escaped_value = escape_curl_quoted(value);
        cfg.push_str("header = \"");
        cfg.push_str(name);
        cfg.push_str(": ");
        cfg.push_str(&escaped_value);
        cfg.push_str("\"\n");
    }
    Some(cfg)
}

fn escape_curl_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

/// Separa la salida de `curl -w "\n%{http_code}"` en `(http_status, body)`.
pub fn split_status_and_body(raw: &str) -> Option<(u16, String)> {
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    let (body, status_str) = trimmed.rsplit_once('\n')?;
    let status: u16 = status_str.trim().parse().ok()?;
    Some((status, body.to_string()))
}

/// Realiza un `GET` HTTPS usando `curl` del sistema, enviando `headers` por `stdin`.
/// Devuelve `Some(body)` solo ante HTTP 200; cualquier error se redacta y devuelve `None`.
pub fn get_json(url: &str, headers: &[(&str, &str)]) -> Option<String> {
    let mut all_headers = Vec::with_capacity(headers.len() + 1);
    all_headers.push(("Accept", "application/json"));
    all_headers.extend_from_slice(headers);
    let stdin_cfg = build_curl_config(&all_headers)?;

    let timeout_str = CURL_TIMEOUT_SECS.to_string();
    let args = [
        "--silent",
        "--show-error",
        "--location",
        "--max-time",
        &timeout_str,
        "--connect-timeout",
        "3",
        "--write-out",
        "\n%{http_code}",
        "--config",
        "-",
        url,
    ];

    let Some(curl_path) = resolve_in_path(curl_binary()) else {
        tracing::debug!(url, "curl no está disponible en PATH para consultar cuota");
        return None;
    };
    let curl_str = curl_path.to_string_lossy();

    let out = run_process(
        &curl_str,
        &args,
        Some(stdin_cfg.as_bytes()),
        Duration::from_secs(CURL_TIMEOUT_SECS + 2),
    )?;

    if out.exit_code != Some(0) {
        let safe_err = symphony_core::redact(out.stderr.trim());
        tracing::debug!(url, status = ?out.exit_code, error = %safe_err, "consulta de cuota falló");
        return None;
    }

    let (status, body) = split_status_and_body(&out.stdout)?;
    if status != 200 {
        tracing::debug!(
            url,
            status,
            "consulta de cuota respondió estado distinto de 200"
        );
        return None;
    }
    Some(body)
}

/// Ejecuta un proceso local (`gh`, `agy`, `curl`) con tope de tiempo y drenado paralelo de stdout/stderr.
/// Nunca entra en pánico; si el binario no existe o excede el plazo, devuelve `None`.
pub fn run_process(
    program: &str,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Option<CommandOutput> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(program, error = %e, "no se pudo lanzar proceso auxiliar de cuotas");
            return None;
        }
    };

    if let Some(bytes) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(bytes);
        // Cerrar stdin de inmediato para que `curl --config -` vea EOF.
        drop(stdin);
    }

    let stdout_pipe = child.stdout.take()?;
    let stderr_pipe = child.stderr.take()?;

    let out_handle = std::thread::spawn(move || read_all_capped(stdout_pipe, 512 * 1024));
    let err_handle = std::thread::spawn(move || read_all_capped(stderr_pipe, 64 * 1024));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    tracing::debug!(
                        program,
                        "proceso auxiliar de cuotas excedió el tiempo límite"
                    );
                    break None;
                }
                std::thread::sleep(Duration::from_millis(CMD_POLL_MS));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    let st = status?;

    Some(CommandOutput {
        exit_code: st.code(),
        stdout,
        stderr,
    })
}

/// Lanza un servidor JSON por stdio, le manda `requests` y devuelve la línea cuyo `id` es
/// `reply_id`. La entrada sigue abierta hasta la respuesta (cerrarla lo apagaría antes de
/// contestar); luego se cierra para que termine solo y, si no lo hace, se mata.
pub fn ask_json_lines(
    program: &Path,
    args: &[&str],
    requests: &str,
    reply_id: i64,
    timeout: Duration,
) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(program = %program.display(), error = %e, "no se pudo lanzar proceso auxiliar de cuotas");
            return None;
        }
    };
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let is_reply = serde_json::from_str::<serde_json::Value>(&line)
                .is_ok_and(|v| v["id"].as_i64() == Some(reply_id));
            if is_reply && tx.send(line).is_err() {
                break;
            }
        }
    });
    let sent = stdin
        .write_all(requests.as_bytes())
        .and_then(|()| stdin.flush());
    let reply = sent.ok().and_then(|()| rx.recv_timeout(timeout).ok());
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(1);
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(CMD_POLL_MS));
    }
    reply
}

fn read_all_capped(pipe: impl Read, max_bytes: usize) -> String {
    let mut buf = Vec::new();
    let _ = pipe.take(max_bytes as u64).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Busca `name` únicamente dentro de `PATH` (en Windows evita que `CreateProcess` recurra
/// a `System32\curl.exe` cuando un test aísla `PATH`).
pub fn resolve_in_path(name: &str) -> Option<std::path::PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn curl_binary() -> &'static str {
    #[cfg(windows)]
    {
        "curl.exe"
    }
    #[cfg(not(windows))]
    {
        "curl"
    }
}

#[cfg(windows)]
fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_window(_cmd: &mut Command) {}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn builds_safe_curl_config_and_rejects_injection() {
        let cfg = build_curl_config(&[
            ("Authorization", "Bearer tok_123\"quoted\\x"),
            ("anthropic-beta", "oauth-2025-04-20"),
        ])
        .unwrap();
        assert_eq!(
            cfg,
            "header = \"Authorization: Bearer tok_123\\\"quoted\\\\x\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\n"
        );
        assert!(build_curl_config(&[("Authorization", "Bearer bad\nurl = http://evil")]).is_none());
        assert!(build_curl_config(&[("Bad:Name", "val")]).is_none());
    }

    #[test]
    fn splits_curl_status_and_body() {
        assert_eq!(
            split_status_and_body("{\"ok\":true}\n200"),
            Some((200, "{\"ok\":true}".to_string()))
        );
        assert_eq!(
            split_status_and_body("{\"err\":\"unauthorized\"}\r\n401\r\n"),
            Some((401, "{\"err\":\"unauthorized\"}\r".to_string()))
        );
        assert_eq!(split_status_and_body("sin-salto"), None);
    }

    #[test]
    fn missing_binary_returns_none_silently() {
        let out = run_process(
            "symphony-binario-inexistente-p22-a4",
            &[],
            None,
            Duration::from_secs(1),
        );
        assert!(out.is_none());
    }
}
