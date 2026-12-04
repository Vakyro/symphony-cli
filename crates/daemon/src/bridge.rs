//! Arranque del puente de Laya (ADR-0025): con `[decision] autostart = true` el daemon levanta
//! el servidor de decisión local (`examples/laya-bridge`) al iniciar y lo detiene al apagarse.
//!
//! Es un proceso hijo opcional que instala el usuario (`pip install laya` en su venv); el core no
//! depende de él. Si el puerto ya responde (otro daemon o uno lanzado a mano) no se lanza otro; si
//! falta Python o `laya`, solo se avisa en el log y todo cae al router determinista.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use symphony_core::{DecisionBackend, DecisionConfig, loopback_endpoint};

/// El script va dentro del binario: `cargo install` no copia `examples/`.
// ponytail: incluido por ruta relativa al repo; si el daemon se publica en crates.io, mover el script al crate.
const SCRIPT: &str = include_str!("../../../examples/laya-bridge/laya_bridge.py");

/// El proceso del puente; muere con el daemon.
pub struct Bridge(Child);

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `<user>/laya-venv/{Scripts/python.exe | bin/python}`.
fn default_python(user_root: &Path) -> PathBuf {
    let venv = user_root.join("laya-venv");
    if cfg!(windows) {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    }
}

/// Lanza el puente si `cfg` lo pide y todavía no hay uno escuchando. `None` si no hace falta o
/// no se pudo (con el motivo en el log).
pub fn start(cfg: &DecisionConfig, user_root: &Path) -> Option<Bridge> {
    if !cfg.autostart || cfg.backend != DecisionBackend::Http {
        return None;
    }
    let (addr, _) = loopback_endpoint(&cfg.url).ok()?;
    if TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
        tracing::info!(%addr, "el servidor de decisión ya está escuchando: no se lanza otro");
        return None;
    }
    let python = if cfg.python.trim().is_empty() {
        default_python(user_root)
    } else {
        PathBuf::from(cfg.python.trim())
    };
    if !python.is_file() {
        tracing::warn!(
            python = %python.display(),
            "decision.autostart: no hay Python con laya; instálalo (pip install laya) o fija decision.python"
        );
        return None;
    }
    match spawn(&python, user_root, addr.port()) {
        Ok(child) => {
            tracing::info!(pid = child.id(), %addr, "servidor de decisión (Laya) arrancado");
            Some(Bridge(child))
        }
        Err(e) => {
            tracing::warn!(error = %e, "no se pudo arrancar el servidor de decisión");
            None
        }
    }
}

fn spawn(python: &Path, user_root: &Path, port: u16) -> std::io::Result<Child> {
    let dir = user_root.join("laya");
    std::fs::create_dir_all(&dir)?;
    let script = dir.join("laya_bridge.py");
    if std::fs::read_to_string(&script).ok().as_deref() != Some(SCRIPT) {
        std::fs::write(&script, SCRIPT)?;
    }
    let logs = user_root.join("logs");
    std::fs::create_dir_all(&logs)?;
    let log = std::fs::File::create(logs.join("laya-bridge.log"))?;
    let mut cmd = Command::new(python);
    cmd.arg(&script)
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn cfg(url: &str) -> DecisionConfig {
        DecisionConfig {
            backend: DecisionBackend::Http,
            url: url.into(),
            autostart: true,
            ..Default::default()
        }
    }

    #[test]
    fn apagado_por_defecto_o_sin_http_no_lanza_nada() {
        let dir = tempfile::tempdir().unwrap();
        let off = DecisionConfig {
            autostart: false,
            ..cfg("http://127.0.0.1:9/decision")
        };
        assert!(start(&off, dir.path()).is_none());
        let none = DecisionConfig {
            backend: DecisionBackend::None,
            ..cfg("http://127.0.0.1:9/decision")
        };
        assert!(start(&none, dir.path()).is_none());
    }

    #[test]
    fn si_el_puerto_ya_responde_no_lanza_otro() {
        let dir = tempfile::tempdir().unwrap();
        let busy = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/decision", busy.local_addr().unwrap());
        assert!(start(&cfg(&url), dir.path()).is_none());
        assert!(
            !dir.path().join("laya").exists(),
            "no debe escribir el script"
        );
    }

    #[test]
    fn sin_python_instalado_solo_avisa() {
        let dir = tempfile::tempdir().unwrap();
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/decision", free.local_addr().unwrap());
        drop(free); // puerto libre
        assert!(start(&cfg(&url), dir.path()).is_none());
    }

    #[test]
    fn python_por_defecto_vive_en_el_venv_del_usuario() {
        let p = default_python(Path::new("/u"));
        assert!(p.starts_with("/u/laya-venv"));
    }

    #[test]
    fn el_script_incluido_es_el_del_puente() {
        assert!(SCRIPT.contains("def decide(") && SCRIPT.contains("/decision"));
    }
}
