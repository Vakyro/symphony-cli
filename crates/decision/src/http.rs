//! HTTP/1.1 mínimo: POST JSON, Content-Length obligatorio, sin proxy ni redirecciones.
//! shortcut: no admite chunked ni compresión; usar cliente aprobado si el contrato los necesita.
use crate::{Decision, DecisionModel, Error, Request, ValidatedDecisions};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use symphony_core::{DecisionBackend, DecisionConfig, loopback_endpoint};

pub struct HttpDecisionModel {
    address: SocketAddr,
    path: String,
    timeout: Duration,
}

impl HttpDecisionModel {
    /// None no crea ningún cliente ni realiza tráfico.
    pub fn from_config(config: &DecisionConfig) -> Result<Option<Self>, Error> {
        config.validate().map_err(Error::Invalid)?;
        if config.backend == DecisionBackend::None {
            return Ok(None);
        }
        Self::new(&config.url, Duration::from_millis(config.timeout_ms)).map(Some)
    }
    pub fn new(url: &str, timeout: Duration) -> Result<Self, Error> {
        let (address, path) = loopback_endpoint(url).map_err(Error::Invalid)?;
        if timeout.is_zero() {
            return Err(Error::Invalid("timeout debe ser positivo".into()));
        }
        Ok(Self {
            address,
            path: path.into(),
            timeout,
        })
    }
}

fn remaining(deadline: Instant) -> Result<Duration, Error> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout de decisión").into()
        })
}
impl DecisionModel for HttpDecisionModel {
    fn decide(&self, request: &Request) -> Result<ValidatedDecisions, Error> {
        request.validate()?;
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or_else(|| Error::Invalid("timeout demasiado grande".into()))?;
        let body = serde_json::to_vec(request)?;
        let headers = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.path,
            self.address,
            body.len()
        );
        let mut stream = TcpStream::connect_timeout(&self.address, remaining(deadline)?)?;
        for mut bytes in [headers.as_bytes(), body.as_slice()] {
            while !bytes.is_empty() {
                stream.set_write_timeout(Some(remaining(deadline)?))?;
                let n = stream.write(bytes)?;
                if n == 0 {
                    return Err(Error::Io(std::io::ErrorKind::WriteZero.into()));
                }
                bytes = &bytes[n..];
            }
        }
        let mut response = Vec::new();
        let header_end = loop {
            if response.len() >= 16384 {
                return Err(Error::Invalid("cabecera HTTP demasiado grande".into()));
            }
            stream.set_read_timeout(Some(remaining(deadline)?))?;
            let mut byte = [0];
            stream.read_exact(&mut byte)?;
            response.push(byte[0]);
            if response.ends_with(b"\r\n\r\n") {
                break response.len();
            }
        };
        let header = std::str::from_utf8(&response)
            .map_err(|_| Error::Invalid("cabecera HTTP inválida".into()))?;
        let mut lines = header.split("\r\n");
        let status = lines.next().unwrap_or_default();
        if !status.starts_with("HTTP/1.1 200 ") && !status.starts_with("HTTP/1.0 200 ") {
            return Err(Error::Invalid("estado HTTP distinto de 200".into()));
        }
        let mut length = None;
        for line in lines.filter(|l| !l.is_empty()) {
            let (key, value) = line
                .split_once(':')
                .ok_or_else(|| Error::Invalid("cabecera HTTP inválida".into()))?;
            if key.eq_ignore_ascii_case("transfer-encoding")
                || key.eq_ignore_ascii_case("content-encoding")
            {
                return Err(Error::Invalid("codificación HTTP no admitida".into()));
            }
            if key.eq_ignore_ascii_case("content-length") {
                if length.is_some() {
                    return Err(Error::Invalid("Content-Length duplicado".into()));
                }
                length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| Error::Invalid("Content-Length inválido".into()))?,
                );
            }
        }
        let length = length
            .filter(|n| *n <= 1024 * 1024)
            .ok_or_else(|| Error::Invalid("Content-Length ausente o mayor que 1 MiB".into()))?;
        response.resize(header_end + length, 0);
        let mut offset = header_end;
        while offset < response.len() {
            stream.set_read_timeout(Some(remaining(deadline)?))?;
            let n = stream.read(&mut response[offset..])?;
            if n == 0 {
                return Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into()));
            }
            offset += n;
        }
        remaining(deadline)?;
        let decisions: Vec<Decision> = serde_json::from_slice(&response[header_end..])?;
        let validated = ValidatedDecisions::new(request, decisions)?;
        remaining(deadline)?;
        Ok(validated)
    }
}
