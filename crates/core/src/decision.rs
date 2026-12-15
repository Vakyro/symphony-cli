//! Configuración opcional del modelo de decisión (ADR-0024), sin tráfico de red.
use serde::Deserialize;
use std::net::{IpAddr, SocketAddr};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionBackend {
    #[default]
    None,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DecisionConfig {
    pub backend: DecisionBackend,
    pub url: String,
    pub timeout_ms: u64,
    /// Arranca el puente de Laya junto con el daemon (ADR-0025). Apagado por defecto.
    pub autostart: bool,
    /// Python con `laya` instalado. Vacío: el venv `~/.symphony/laya-venv`.
    pub python: String,
}

impl Default for DecisionConfig {
    fn default() -> Self {
        Self {
            backend: DecisionBackend::None,
            url: "http://127.0.0.1:8080/".into(),
            timeout_ms: 1000,
            autostart: false,
            python: String::new(),
        }
    }
}

/// Solo los campos presentes sustituyen la configuración global.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DecisionOverride {
    pub backend: Option<DecisionBackend>,
    pub url: Option<String>,
    pub timeout_ms: Option<u64>,
}

impl DecisionConfig {
    pub fn with_project(&self, project: Option<&DecisionOverride>) -> Result<Self, String> {
        let mut config = self.clone();
        if let Some(p) = project {
            if let Some(v) = p.backend {
                config.backend = v;
            }
            if let Some(v) = &p.url {
                config.url = v.clone();
            }
            if let Some(v) = p.timeout_ms {
                config.timeout_ms = v;
            }
        }
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.timeout_ms == 0 {
            return Err("decision.timeout_ms debe ser positivo".into());
        }
        loopback_endpoint(&self.url)?;
        Ok(())
    }
}

/// Analiza HTTP sin DNS, credenciales, fragmentos ni caracteres de control.
/// Devuelve el destino y la ruta; el puerto predeterminado es 80.
pub fn loopback_endpoint(url: &str) -> Result<(SocketAddr, &str), String> {
    let invalid = || "decision.url requiere HTTP a una IP literal de loopback".to_string();
    if !url.is_ascii()
        || url.bytes().any(|b| b <= b' ' || b == 127)
        || url.contains(['@', '#', '\\'])
    {
        return Err(invalid());
    }
    let rest = url.strip_prefix("http://").ok_or_else(invalid)?;
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, "/"), |(a, _)| (a, &rest[a.len()..]));
    let address = if let Ok(address) = authority.parse::<SocketAddr>() {
        address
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
        SocketAddr::new(ip, 80)
    };
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(invalid());
    }
    Ok((address, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configuracion_y_override_parcial() {
        let global = DecisionConfig {
            backend: DecisionBackend::Http,
            timeout_ms: 42,
            ..Default::default()
        };
        let p = DecisionOverride {
            url: Some("http://[::1]:9000/infer".into()),
            ..Default::default()
        };
        let merged = global.with_project(Some(&p)).unwrap();
        assert_eq!(merged.backend, DecisionBackend::Http);
        assert_eq!(merged.timeout_ms, 42);
        assert_eq!(merged.url, p.url.unwrap());
        assert_eq!(DecisionConfig::default().backend, DecisionBackend::None);
        assert!(
            DecisionConfig {
                timeout_ms: 0,
                ..global
            }
            .validate()
            .is_err()
        );
    }
    #[test]
    fn urls_solo_loopback() {
        for url in ["http://127.0.0.2:80/a", "http://[::1]/"] {
            assert!(loopback_endpoint(url).is_ok(), "{url}");
        }
        for url in [
            "http://localhost/",
            "http://::1/",
            "http://[[::1]]/",
            "http://[127.0.0.1]/",
            "http://example.com/",
            "https://127.0.0.1/",
            "http://192.168.1.1/",
            "http://user@127.0.0.1/",
            "http://127.0.0.1/\r\nx",
            "http://[::ffff:127.0.0.1]/",
            "http://127.0.0.1/#x",
        ] {
            assert!(loopback_endpoint(url).is_err(), "{url}");
        }
    }
}
