//! Cliente HTTP/1.1 mínimo sobre `TcpStream` para Ollama local (ADR-0026 §3).
//!
//! Solo permite direcciones de loopback (`127.0.0.1`, `[::1]` o `localhost` resuelto sin DNS).
//! Admite respuestas `Content-Length` y `Transfer-Encoding: chunked` (el formato real de
//! `/api/chat` con `stream: true`) sin depender de `reqwest` ni de un runtime async.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine as _;

/// Puerto por defecto del demonio local de Ollama.
pub const DEFAULT_PORT: u16 = 11434;
/// Dirección loopback por defecto de Ollama.
pub const DEFAULT_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_PORT);

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_JSON_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CHUNK_HEADER_BYTES: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum OllamaHttpError {
    #[error("dirección de Ollama inválida: {0}")]
    InvalidHost(String),
    #[error("no se pudo conectar con Ollama: {0}")]
    Connect(std::io::Error),
    #[error("error de E/S con Ollama: {0}")]
    Io(#[from] std::io::Error),
    #[error("respuesta HTTP inválida de Ollama: {0}")]
    Protocol(String),
    #[error("Ollama respondió HTTP {status}: {body}")]
    HttpStatus { status: u16, body: String },
}

/// Resuelve la dirección loopback de Ollama desde `explicit`, `OLLAMA_HOST` o `127.0.0.1:11434`.
pub fn resolve_host(explicit: Option<&str>) -> Result<SocketAddr, OllamaHttpError> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_loopback_addr(raw);
    }
    if let Ok(env_val) = std::env::var("OLLAMA_HOST") {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            return parse_loopback_addr(trimmed);
        }
    }
    Ok(DEFAULT_ADDR)
}

/// Analiza una dirección de Ollama estrictamente local (sin DNS externo ni TLS).
///
/// Acepta `http://127.0.0.1:11434`, `http://localhost:11434`, `http://[::1]:11434`,
/// `127.0.0.1:11434`, `localhost:11434`, `127.0.0.1` o `localhost` (puerto por defecto 11434).
pub fn parse_loopback_addr(raw: &str) -> Result<SocketAddr, OllamaHttpError> {
    let invalid = || {
        OllamaHttpError::InvalidHost(format!(
            "se requiere HTTP o dirección de loopback (recibido `{raw}`)"
        ))
    };
    let s = raw.trim();
    if s.is_empty()
        || !s.is_ascii()
        || s.bytes().any(|b| b <= b' ' || b == 127)
        || s.contains(['@', '#', '\\', '?'])
    {
        return Err(invalid());
    }
    let without_scheme = if let Some(rest) = s.strip_prefix("http://") {
        rest
    } else if s.contains("://") {
        return Err(invalid());
    } else {
        s
    };
    let authority = match without_scheme.split_once('/') {
        Some((host, "")) => host,
        Some(_) => return Err(invalid()),
        None => without_scheme,
    };
    if authority.is_empty() {
        return Err(invalid());
    }
    // `localhost` se mapea directo a 127.0.0.1 sin invocar DNS.
    if authority.eq_ignore_ascii_case("localhost") {
        return Ok(DEFAULT_ADDR);
    }
    if let Some((host, port_str)) = authority.rsplit_once(':')
        && host.eq_ignore_ascii_case("localhost")
    {
        let port = port_str.parse::<u16>().map_err(|_| invalid())?;
        if port == 0 {
            return Err(invalid());
        }
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    }
    let addr = if let Ok(addr) = authority.parse::<SocketAddr>() {
        addr
    } else {
        let bracketed = authority
            .strip_prefix('[')
            .and_then(|a| a.strip_suffix(']'));
        let ip = bracketed
            .unwrap_or(authority)
            .parse::<IpAddr>()
            .map_err(|_| invalid())?;
        if ip.is_ipv6() != bracketed.is_some() {
            return Err(invalid());
        }
        SocketAddr::new(ip, DEFAULT_PORT)
    };
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return Err(invalid());
    }
    Ok(addr)
}

/// Codifica una imagen en disco a base64 estándar (formato de `messages[].images` en Ollama).
pub fn encode_image_base64(path: &Path) -> Result<String, std::io::Error> {
    let bytes = std::fs::read(path)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(&bytes))
}

#[derive(Debug, Clone, Copy)]
struct ResponseHead {
    status: u16,
    chunked: bool,
    content_length: Option<usize>,
}

fn remaining(deadline: Instant) -> Result<Duration, OllamaHttpError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| {
            OllamaHttpError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timeout esperando respuesta de Ollama",
            ))
        })
}

fn write_all_with_timeout(
    stream: &mut TcpStream,
    chunks: &[&[u8]],
    deadline: Instant,
) -> Result<(), OllamaHttpError> {
    for &chunk in chunks {
        let mut rest = chunk;
        while !rest.is_empty() {
            stream.set_write_timeout(Some(remaining(deadline)?))?;
            let n = stream.write(rest)?;
            if n == 0 {
                return Err(OllamaHttpError::Io(std::io::ErrorKind::WriteZero.into()));
            }
            rest = &rest[n..];
        }
    }
    Ok(())
}

/// Lee una línea hasta `\n` (incluido) sin superar `max` bytes. Devuelve `0` en EOF limpio.
fn read_bounded_line(
    reader: &mut impl BufRead,
    max: usize,
    out: &mut Vec<u8>,
) -> Result<usize, OllamaHttpError> {
    out.clear();
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(out.len());
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len() + take > max {
                return Err(OllamaHttpError::Protocol(
                    "línea HTTP supera el tamaño máximo permitido".into(),
                ));
            }
            out.extend_from_slice(&buf[..take]);
            reader.consume(take);
            return Ok(out.len());
        }
        let available = buf.len();
        if out.len() + available > max {
            return Err(OllamaHttpError::Protocol(
                "línea HTTP supera el tamaño máximo permitido".into(),
            ));
        }
        out.extend_from_slice(buf);
        reader.consume(available);
    }
}

fn read_response_head(reader: &mut impl BufRead) -> Result<ResponseHead, OllamaHttpError> {
    let mut line = Vec::new();
    let mut total = 0usize;
    let n = read_bounded_line(reader, MAX_HEADER_BYTES, &mut line)?;
    if n == 0 {
        return Err(OllamaHttpError::Protocol(
            "conexión cerrada sin línea de estado HTTP".into(),
        ));
    }
    total += n;
    let status_line = std::str::from_utf8(&line)
        .map_err(|_| OllamaHttpError::Protocol("línea de estado no UTF-8".into()))?
        .trim_end_matches(['\r', '\n']);
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(OllamaHttpError::Protocol(format!(
            "versión HTTP no admitida: `{status_line}`"
        )));
    }
    let status = parts
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            OllamaHttpError::Protocol(format!("código de estado HTTP inválido: `{status_line}`"))
        })?;

    let mut chunked = false;
    let mut content_length = None;

    loop {
        let rem = MAX_HEADER_BYTES.saturating_sub(total);
        if rem == 0 {
            return Err(OllamaHttpError::Protocol(
                "cabeceras HTTP demasiado grandes".into(),
            ));
        }
        let n = read_bounded_line(reader, rem, &mut line)?;
        if n == 0 {
            return Err(OllamaHttpError::Protocol(
                "cabeceras HTTP incompletas".into(),
            ));
        }
        total += n;
        let text = std::str::from_utf8(&line)
            .map_err(|_| OllamaHttpError::Protocol("cabecera HTTP no UTF-8".into()))?
            .trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            break;
        }
        let (key, value) = text
            .split_once(':')
            .ok_or_else(|| OllamaHttpError::Protocol(format!("cabecera mal formada: `{text}`")))?;
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("content-encoding")
            && !value.eq_ignore_ascii_case("identity")
            && !value.is_empty()
        {
            return Err(OllamaHttpError::Protocol(format!(
                "Content-Encoding no admitido: `{value}`"
            )));
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            if value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else {
                return Err(OllamaHttpError::Protocol(format!(
                    "Transfer-Encoding no admitido: `{value}`"
                )));
            }
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(OllamaHttpError::Protocol(
                    "cabecera Content-Length duplicada".into(),
                ));
            }
            content_length = Some(value.parse::<usize>().map_err(|_| {
                OllamaHttpError::Protocol(format!("Content-Length inválido: `{value}`"))
            })?);
        }
    }

    Ok(ResponseHead {
        status,
        chunked,
        content_length,
    })
}

fn read_chunk_size(reader: &mut impl BufRead) -> Result<usize, OllamaHttpError> {
    let mut line = Vec::new();
    let n = read_bounded_line(reader, MAX_CHUNK_HEADER_BYTES, &mut line)?;
    if n == 0 {
        return Err(OllamaHttpError::Protocol(
            "fin inesperado leyendo tamaño de chunk".into(),
        ));
    }
    let text = std::str::from_utf8(&line)
        .map_err(|_| OllamaHttpError::Protocol("tamaño de chunk no UTF-8".into()))?
        .trim_end_matches(['\r', '\n']);
    let hex = text.split(';').next().unwrap_or("").trim();
    usize::from_str_radix(hex, 16)
        .map_err(|_| OllamaHttpError::Protocol(format!("tamaño de chunk inválido: `{text}`")))
}

fn consume_chunk_crlf(reader: &mut impl BufRead) -> Result<(), OllamaHttpError> {
    let mut line = Vec::new();
    let n = read_bounded_line(reader, 16, &mut line)?;
    if n == 0 || !line.iter().all(|&b| b == b'\r' || b == b'\n') {
        return Err(OllamaHttpError::Protocol(
            "delimitador de chunk inválido".into(),
        ));
    }
    Ok(())
}

fn drain_chunk_trailers(reader: &mut impl BufRead) -> Result<(), OllamaHttpError> {
    let mut line = Vec::new();
    let mut seen = 0usize;
    loop {
        let n = read_bounded_line(reader, MAX_CHUNK_HEADER_BYTES, &mut line)?;
        if n == 0 {
            return Ok(());
        }
        let trimmed = line.iter().all(|&b| b == b'\r' || b == b'\n');
        if trimmed {
            return Ok(());
        }
        seen += n;
        if seen > MAX_HEADER_BYTES {
            return Err(OllamaHttpError::Protocol(
                "trailers chunked demasiado grandes".into(),
            ));
        }
    }
}

fn read_body_bytes(
    reader: &mut impl BufRead,
    head: ResponseHead,
    max_bytes: usize,
) -> Result<Vec<u8>, OllamaHttpError> {
    let mut out = Vec::new();
    if head.chunked {
        loop {
            let size = read_chunk_size(reader)?;
            if size == 0 {
                drain_chunk_trailers(reader)?;
                break;
            }
            if out.len().saturating_add(size) > max_bytes {
                return Err(OllamaHttpError::Protocol(
                    "cuerpo chunked supera el límite permitido".into(),
                ));
            }
            let start = out.len();
            out.resize(start + size, 0);
            reader.read_exact(&mut out[start..])?;
            consume_chunk_crlf(reader)?;
        }
        return Ok(out);
    }
    if let Some(len) = head.content_length {
        if len > max_bytes {
            return Err(OllamaHttpError::Protocol(
                "Content-Length supera el límite permitido".into(),
            ));
        }
        out.resize(len, 0);
        reader.read_exact(&mut out)?;
        return Ok(out);
    }
    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    limited.read_to_end(&mut out)?;
    if out.len() > max_bytes {
        return Err(OllamaHttpError::Protocol(
            "cuerpo HTTP supera el límite permitido".into(),
        ));
    }
    Ok(out)
}

/// Hace `GET <path>` a Ollama y devuelve `(status, body)`.
pub fn get_json(
    addr: SocketAddr,
    path: &str,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), OllamaHttpError> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| OllamaHttpError::Protocol("timeout demasiado grande".into()))?;
    let mut stream = TcpStream::connect_timeout(&addr, remaining(deadline)?)
        .map_err(OllamaHttpError::Connect)?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
    );
    write_all_with_timeout(&mut stream, &[req.as_bytes()], deadline)?;
    stream.set_read_timeout(Some(remaining(deadline)?))?;
    let mut reader = BufReader::new(stream);
    let head = read_response_head(&mut reader)?;
    let body = read_body_bytes(&mut reader, head, MAX_JSON_BODY_BYTES)?;
    Ok((head.status, body))
}

fn emit_complete_lines(
    pending: &mut Vec<u8>,
    on_line: &mut impl FnMut(&str) -> std::io::Result<()>,
) -> Result<(), OllamaHttpError> {
    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
        let raw = &pending[..pos];
        let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
        if !trimmed.is_empty() {
            let text = std::str::from_utf8(trimmed)
                .map_err(|_| OllamaHttpError::Protocol("línea NDJSON no UTF-8".into()))?;
            on_line(text)?;
        }
        pending.drain(..=pos);
    }
    if pending.len() > MAX_LINE_BYTES {
        return Err(OllamaHttpError::Protocol(
            "línea NDJSON supera el tamaño máximo".into(),
        ));
    }
    Ok(())
}

/// Hace `POST <path>` con JSON y entrega cada línea NDJSON a `on_line` conforme llega.
pub fn post_ndjson_stream(
    addr: SocketAddr,
    path: &str,
    body: &[u8],
    connect_timeout: Duration,
    read_timeout: Duration,
    mut on_line: impl FnMut(&str) -> std::io::Result<()>,
) -> Result<(), OllamaHttpError> {
    let write_deadline = Instant::now()
        .checked_add(connect_timeout.max(Duration::from_secs(30)))
        .ok_or_else(|| OllamaHttpError::Protocol("timeout demasiado grande".into()))?;
    let mut stream =
        TcpStream::connect_timeout(&addr, connect_timeout).map_err(OllamaHttpError::Connect)?;
    let headers = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAccept: application/x-ndjson\r\nAccept-Encoding: identity\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    write_all_with_timeout(&mut stream, &[headers.as_bytes(), body], write_deadline)?;
    stream.set_read_timeout(Some(read_timeout))?;

    let mut reader = BufReader::new(stream);
    let head = read_response_head(&mut reader)?;
    if head.status != 200 {
        let err_bytes =
            read_body_bytes(&mut reader, head, MAX_ERROR_BODY_BYTES).unwrap_or_default();
        let err_text = String::from_utf8_lossy(&err_bytes).trim().to_string();
        return Err(OllamaHttpError::HttpStatus {
            status: head.status,
            body: err_text,
        });
    }

    let mut pending = Vec::new();
    if head.chunked {
        let mut scratch = [0u8; 8192];
        loop {
            let mut rem = read_chunk_size(&mut reader)?;
            if rem == 0 {
                drain_chunk_trailers(&mut reader)?;
                break;
            }
            while rem > 0 {
                let want = rem.min(scratch.len());
                let n = reader.read(&mut scratch[..want])?;
                if n == 0 {
                    return Err(OllamaHttpError::Io(
                        std::io::ErrorKind::UnexpectedEof.into(),
                    ));
                }
                pending.extend_from_slice(&scratch[..n]);
                emit_complete_lines(&mut pending, &mut on_line)?;
                rem -= n;
            }
            consume_chunk_crlf(&mut reader)?;
        }
    } else if let Some(len) = head.content_length {
        let mut limited = reader.take(len as u64);
        let mut line = Vec::new();
        loop {
            let n = read_bounded_line(&mut limited, MAX_LINE_BYTES, &mut line)?;
            if n == 0 {
                break;
            }
            let trimmed = line.strip_suffix(b"\n").unwrap_or(&line);
            let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
            if !trimmed.is_empty() {
                let text = std::str::from_utf8(trimmed)
                    .map_err(|_| OllamaHttpError::Protocol("línea NDJSON no UTF-8".into()))?;
                on_line(text)?;
            }
        }
        return Ok(());
    } else {
        let mut line = Vec::new();
        loop {
            let n = read_bounded_line(&mut reader, MAX_LINE_BYTES, &mut line)?;
            if n == 0 {
                break;
            }
            let trimmed = line.strip_suffix(b"\n").unwrap_or(&line);
            let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
            if !trimmed.is_empty() {
                let text = std::str::from_utf8(trimmed)
                    .map_err(|_| OllamaHttpError::Protocol("línea NDJSON no UTF-8".into()))?;
                on_line(text)?;
            }
        }
        return Ok(());
    }

    // Última línea sin `\n` al cierre de chunked.
    let trailing = pending.strip_suffix(b"\r").unwrap_or(&pending);
    if !trailing.is_empty() {
        let text = std::str::from_utf8(trailing)
            .map_err(|_| OllamaHttpError::Protocol("línea NDJSON no UTF-8".into()))?;
        on_line(text)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_loopback_acepta_formas_locales_y_rechaza_remotas() {
        assert_eq!(
            parse_loopback_addr("http://127.0.0.1:11434").unwrap(),
            DEFAULT_ADDR
        );
        assert_eq!(
            parse_loopback_addr("http://127.0.0.1:11434/").unwrap(),
            DEFAULT_ADDR
        );
        assert_eq!(
            parse_loopback_addr("http://localhost:11434").unwrap(),
            DEFAULT_ADDR
        );
        assert_eq!(parse_loopback_addr("localhost").unwrap(), DEFAULT_ADDR);
        assert_eq!(parse_loopback_addr("127.0.0.1").unwrap(), DEFAULT_ADDR);
        assert_eq!(
            parse_loopback_addr("localhost:12345").unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345)
        );
        assert_eq!(
            parse_loopback_addr("http://[::1]:11434").unwrap(),
            "[::1]:11434".parse::<SocketAddr>().unwrap()
        );

        for bad in [
            "",
            "https://127.0.0.1:11434",
            "http://example.com:11434",
            "http://192.168.1.5:11434",
            "http://127.0.0.1:11434/api",
            "http://user@127.0.0.1:11434",
            "http://127.0.0.1:0",
            "localhost:0",
        ] {
            assert!(parse_loopback_addr(bad).is_err(), "{bad}");
        }
    }
}
