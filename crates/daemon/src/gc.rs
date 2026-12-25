//! Que Symphony no se coma el disco (pedido de Leo, 2026-10-24).
//!
//! - Los agentes de un proyecto Rust se turnan los `build-dir` de Cargo (lo intermedio) de
//!   `<home>/cache/cargo-build/<n>`: las dependencias se compilan pocas veces y no una por
//!   worktree, y nunca hay dos agentes vivos en la misma carpeta ([`cargo_env`]). Los binarios finales quedan en el `target/` de cada worktree:
//!   compartido, el `symphonyd.exe` de un agente pisaba el de otro (dogfooding 2026-10-26).
//! - El worktree de un agente cancelado, ya integrado o completado hace más de 7 días se borra
//!   (la rama queda; el diff sale del checkpoint). Uno con cambios sin commitear no se toca.

use std::path::{Path, PathBuf};

use symphony_git::Repo;
use symphony_store::repo;

use crate::runtime::{Runtime, now_ms};

/// Tope del `target/` compartido: al arrancar, si lo pasa, se borra entero (es caché).
/// ponytail: tope fijo; hacerlo configurable si alguien lo pide.
const CARGO_TARGET_CAP: u64 = 15 * 1024 * 1024 * 1024;

/// Cuánto se guarda el worktree de un agente completado que nadie integró con Symphony.
const COMPLETED_KEEP_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Quién usa una carpeta de la caché: la ruta de su worktree.
const OWNER: &str = "symphony-owner";

/// Una carpeta usada hace menos que esto no se le quita a su dueño aunque no se le vea vivo (puede
/// estar validando).
const SLOT_LEASE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

fn cargo_cache(home: &Path) -> PathBuf {
    home.join("cache").join("cargo-build")
}

/// Donde estaba la caché antes de 2026-10-26 (un `target/` entero compartido): se borra.
fn legacy_cargo_target(home: &Path) -> PathBuf {
    home.join("cache").join("cargo-target")
}

/// `CARGO_BUILD_BUILD_DIR` para un worktree de Symphony con `Cargo.toml`, salvo que el usuario ya
/// haya elegido dónde compila.
///
/// Cada carpeta tiene un solo dueño a la vez. Cargo no distingue dos worktrees del mismo repo
/// (mismos nombres, mismas huellas): con la carpeta compartida daba por fresco lo compilado con el
/// código de otro, y un agente probaba un binario ajeno (P23, ADR-0028 §1). Al cambiar de dueño se
/// reutilizan las dependencias y se borran las huellas de los crates del proyecto.
/// `busy` dice si el worktree dueño tiene un agente vivo.
pub fn cargo_env(
    home: &Path,
    worktree: &Path,
    busy: &dyn Fn(&Path) -> bool,
) -> Vec<(String, String)> {
    let ours = norm(worktree).starts_with(&format!("{}/", norm(&home.join("worktrees"))));
    if !ours
        || !worktree.join("Cargo.toml").is_file()
        || std::env::var_os("CARGO_TARGET_DIR").is_some()
        || std::env::var_os("CARGO_BUILD_BUILD_DIR").is_some()
    {
        return Vec::new();
    }
    match claim_slot(&cargo_cache(home), worktree, busy) {
        Ok(dir) => vec![("CARGO_BUILD_BUILD_DIR".into(), dir.display().to_string())],
        Err(e) => {
            // Sin carpeta propia compila en su `target/`: más lento, nunca con código ajeno.
            tracing::warn!(error = %e, "no se pudo asignar la caché de Cargo");
            Vec::new()
        }
    }
}

/// En Windows las rutas no distinguen mayúsculas (`Desktop` y `desktop` son lo mismo).
fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if cfg!(windows) { s.to_lowercase() } else { s }
}

fn claim_slot(
    cache: &Path,
    worktree: &Path,
    busy: &dyn Fn(&Path) -> bool,
) -> std::io::Result<PathBuf> {
    static CLAIMING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = CLAIMING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let slot = |n: u32| cache.join(n.to_string());
    let owner = |n: u32| std::fs::read_to_string(slot(n).join(OWNER)).ok();
    let mine = norm(worktree);
    let count = (0..).take_while(|n| slot(*n).is_dir()).count();
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    let taken = |n: &u32| {
        owner(*n).is_some_and(|o| {
            let o = Path::new(&o);
            let recent = std::fs::metadata(slot(*n).join(OWNER))
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|e| e < SLOT_LEASE));
            o.exists() && (recent || busy(o))
        })
    };
    let n = (0..count)
        .find(|n| owner(*n).is_some_and(|o| norm(Path::new(&o)) == mine))
        .or_else(|| (0..count).find(|n| !taken(n)))
        .unwrap_or(count);
    let dir = slot(n);
    std::fs::create_dir_all(&dir)?;
    if owner(n).is_none_or(|o| norm(Path::new(&o)) != mine) {
        forget_members(&dir, &member_names(worktree))?;
    }
    std::fs::write(dir.join(OWNER), worktree.display().to_string())?;
    Ok(dir)
}

/// Nombres de los paquetes del proyecto: el `name` de cada `[package]` de sus `Cargo.toml`.
fn member_names(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        if let Ok(text) = std::fs::read_to_string(dir.join("Cargo.toml"))
            && let Ok(doc) = text.parse::<toml_edit::DocumentMut>()
            && let Some(name) = doc
                .get("package")
                .and_then(|p| p.get("name"))
                .and_then(|n| n.as_str())
        {
            out.push(name.to_string());
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        dirs.extend(
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter(|e| {
                    let n = e.file_name();
                    let n = n.to_string_lossy();
                    !n.starts_with('.') && n != "target" && n != "node_modules"
                })
                .map(|e| e.path()),
        );
    }
    out
}

/// Borra las huellas de esos paquetes: Cargo los vuelve a compilar y conserva las dependencias.
/// Están en `<perfil>/.fingerprint/<nombre>-<hash>` y, en Cargo más nuevo (visto en 1.101), en
/// `<perfil>/build/<nombre>/<hash>/fingerprint`. El perfil puede ir bajo `<triple>/`.
fn forget_members(build_dir: &Path, names: &[String]) -> std::io::Result<()> {
    let subdirs = |d: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(d)
            .map(|es| {
                es.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default()
    };
    let is_member = |entry: &Path| {
        let name = entry
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let without_hash = name.rsplit_once('-').map_or("", |(n, _)| n);
        names.iter().any(|m| *m == name || m == without_hash)
    };
    let profiles = subdirs(build_dir);
    let nested: Vec<PathBuf> = profiles.iter().flat_map(|d| subdirs(d)).collect();
    for profile in profiles.iter().chain(&nested) {
        for entry in [".fingerprint", "build"]
            .iter()
            .flat_map(|d| subdirs(&profile.join(d)))
            .filter(|e| is_member(e))
        {
            std::fs::remove_dir_all(&entry)?;
        }
    }
    Ok(())
}

/// Variables con las que cada herramienta limita sus procesos en paralelo.
const JOB_VARS: [&str; 3] = [
    "CARGO_BUILD_JOBS",
    "NEXTEST_TEST_THREADS",
    "VITEST_MAX_WORKERS",
];

/// Procesos en paralelo que caben por comando pesado: el 60 % de la RAM a 1.5 GB cada uno (el
/// pico medido de `rustc`, `cl` y `node` fue 1.1–1.9 GB), repartido entre los slots.
fn jobs_for(ram_bytes: u64, cpus: usize, heavy_slots: usize) -> usize {
    let fit = ram_bytes / 5 * 3 / (1536 * 1024 * 1024);
    (usize::try_from(fit).unwrap_or(usize::MAX) / heavy_slots.max(1)).clamp(1, cpus.max(1))
}

/// Tope de paralelismo para los comandos de un agente. Lo que el usuario ya fijó no se toca.
pub fn jobs_env(home: &Path) -> Vec<(String, String)> {
    let slots = symphony_core::load_or_create(&symphony_core::SymphonyHome::user_for(home))
        .map(|c| symphony_scheduler::Limits::from_config(&c.performance).max_heavy)
        .unwrap_or(1);
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let jobs = jobs_for(sys.total_memory(), cpus, slots).to_string();
    JOB_VARS
        .iter()
        .filter(|k| std::env::var_os(k).is_none())
        .map(|k| ((*k).to_string(), jobs.clone()))
        .collect()
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

impl Runtime {
    /// Variables de compilación para los comandos que corren en `worktree`.
    pub(crate) fn build_env(&self, worktree: &Path) -> Vec<(String, String)> {
        let live: Vec<String> = {
            let ids: Vec<_> = self
                .live
                .lock()
                .map(|l| l.keys().copied().collect())
                .unwrap_or_default();
            self.reader
                .lock()
                .map(|c| {
                    ids.into_iter()
                        .filter_map(|id| repo::get_agent(&c, id).ok()?.worktree_id)
                        .filter_map(|w| repo::get_worktree(&c, w).ok())
                        .map(|w| norm(Path::new(&w.path)))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut env = cargo_env(&self.home, worktree, &|o| live.contains(&norm(o)));
        env.extend(jobs_env(&self.home));
        env
    }

    /// Borra los worktrees que ya no hacen falta y, si `trim_cache`, el `target/` compartido
    /// cuando pasa el tope. Best effort: lo que falla queda para la próxima vez.
    pub async fn reclaim_disk(&self, trim_cache: bool) {
        let rows = {
            let Ok(conn) = self.reader.lock() else { return };
            repo::reclaimable_worktrees(&conn, now_ms() - COMPLETED_KEEP_MS).unwrap_or_default()
        };
        let home = self.home.clone();
        let removed = tokio::task::spawn_blocking(move || {
            if trim_cache {
                let _ = std::fs::remove_dir_all(legacy_cargo_target(&home));
                let cache = cargo_cache(&home);
                if dir_size(&cache) > CARGO_TARGET_CAP {
                    tracing::info!(path = %cache.display(), "caché de Cargo compartida sobre el tope: se borra");
                    let _ = std::fs::remove_dir_all(&cache);
                }
            }
            rows.into_iter()
                .filter_map(|(id, path, root)| {
                    let path = PathBuf::from(path);
                    let repo = Repo::at(&root);
                    if path.exists() {
                        // Archivos nuevos sin commitear también son trabajo (revisión de P13).
                        if !Repo::at(&path).has_no_work().unwrap_or(false) {
                            tracing::info!(path = %path.display(), "worktree con cambios sin commitear: no se borra");
                            return None;
                        }
                        // Si git no puede (en Windows, un archivo abierto), se reintenta otro día:
                        // borrar a mano lo dejaría a medias.
                        repo.worktree_remove(&path, true).ok()?;
                    }
                    let _ = repo.worktree_prune();
                    Some(id)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        if removed.is_empty() {
            return;
        }
        tracing::info!(count = removed.len(), "worktrees terminados borrados");
        let _ = self
            .writer
            .write(Box::new(move |t| {
                let now = now_ms();
                for id in removed {
                    repo::set_worktree_status(t, id, "REMOVED", None, now)?;
                }
                Ok(())
            }))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El fallo real de P23, con Cargo de verdad: el segundo worktree tiene fuentes más viejas que
    /// lo compilado por el primero y aun así tiene que correr su propio código.
    #[test]
    fn a_worktree_never_runs_what_another_one_compiled() {
        if std::env::var_os("CARGO_TARGET_DIR").is_some()
            || std::env::var_os("CARGO_BUILD_BUILD_DIR").is_some()
        {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join(".symphony");
        let make = |name: &str| {
            let wt = home.join("worktrees").join("p").join(name);
            std::fs::create_dir_all(wt.join("src")).unwrap();
            std::fs::write(
                wt.join("Cargo.toml"),
                "[package]\nname = \"quien\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
            )
            .unwrap();
            std::fs::write(
                wt.join("src/main.rs"),
                format!("fn main() {{ print!(\"{name}\"); }}"),
            )
            .unwrap();
            wt
        };
        // Los dos existen antes de compilar: las fuentes de `adagio` son más viejas que el binario.
        let (a, b) = (make("allegro"), make("adagio"));
        // El `cargo` que corre los tests, para poder probar otra versión.
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| env!("CARGO").into());
        let run = |wt: &Path, env: &[(String, String)]| {
            let out = std::process::Command::new(&cargo)
                .args(["run", "-q", "--offline"])
                .current_dir(wt)
                .envs(env.iter().cloned())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let idle = |_: &Path| false;
        let env_a = cargo_env(&home, &a, &idle);
        assert_eq!(run(&a, &env_a), "allegro");
        // `allegro` sigue ahí: `adagio` va a otra carpeta.
        assert_ne!(cargo_env(&home, &b, &idle), env_a);
        // `allegro` se fue: `adagio` hereda su carpeta, pero no su código.
        std::fs::remove_dir_all(home.join("cache/cargo-build/1")).unwrap();
        std::fs::remove_dir_all(&a).unwrap();
        let env_b = cargo_env(&home, &b, &idle);
        assert_eq!(env_b, env_a);
        assert_eq!(run(&b, &env_b), "adagio");
    }

    #[test]
    fn parallel_jobs_follow_the_ram_not_just_the_cpus() {
        const GB: u64 = 1024 * 1024 * 1024;
        assert_eq!(jobs_for(16 * GB, 8, 1), 6);
        assert_eq!(jobs_for(16 * GB, 8, 3), 2);
        assert_eq!(jobs_for(4 * GB, 8, 3), 1, "nunca cero");
        assert_eq!(jobs_for(128 * GB, 8, 1), 8, "ni más que los hilos");
    }
}
