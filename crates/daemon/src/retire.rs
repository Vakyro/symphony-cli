//! Agentes efímeros (pedido de Leo, 2026-12-03): un agente que termina (completado o detenido)
//! no se queda en la lista. Deja una línea en `<proyecto>/.symphony/SYMPHONY.md` con su nombre y
//! lo que hizo, se borra su worktree y su memoria en la base, y solo queda su rama con los
//! commits (para integrarla). Runs y uso se conservan: alimentan cuotas y salud.

use std::io::Write;
use std::path::{Path, PathBuf};

use symphony_core::{AgentId, WorktreeId, agent_name};
use symphony_git::Repo;
use symphony_store::repo;

use crate::runtime::{Runtime, now_ms};

/// Lo que hace falta para escribir el resumen y limpiar.
struct Retiring {
    name: String,
    title: String,
    model: String,
    root: PathBuf,
    worktree: Option<(WorktreeId, PathBuf, String, String)>,
}

impl Runtime {
    /// Lo llama el reactor de estados cuando un agente queda `COMPLETED` o `CANCELLED`. No retira
    /// al chat, a un planeador de `/orchester` (su plan se lee de su worktree al aprobarlo) ni a
    /// los que están en una revisión (el veredicto vive en `reviews`).
    pub async fn retire_finished(&self, agent: AgentId, completed: bool) {
        let keep = {
            let Ok(c) = self.reader.lock() else { return };
            keeps_its_memory(&c, agent)
        };
        if !keep {
            self.retire(agent, if completed { "completado" } else { "detenido" })
                .await;
        }
    }

    /// Retira un agente terminado. `outcome`: «completado», «detenido»… Nunca falla hacia
    /// afuera: lo que no se pudo hacer queda en el log y el agente sigue visible.
    pub async fn retire(&self, agent: AgentId, outcome: &str) {
        let info = {
            let Ok(c) = self.reader.lock() else { return };
            retiring(&c, agent)
        };
        let Some(info) = info else {
            tracing::warn!(agent = %agent, "no se pudo leer el agente a retirar");
            return;
        };
        let outcome = outcome.to_string();
        let wt = info.worktree.clone();
        let removed = tokio::task::spawn_blocking(move || {
            let commits = wt
                .as_ref()
                .map(|(_, _, branch, base)| commit_subjects(&info.root, base, branch))
                .unwrap_or_default();
            let line = summary_line(&info, &outcome, &commits, now_ms());
            if let Err(e) = append_summary(&info.root, &line) {
                tracing::warn!(error = %e, "no se pudo escribir el resumen del agente");
            }
            let (id, path, _, _) = wt?;
            if path.exists() {
                // Lo que quedó sin commitear también es trabajo: va a la rama antes de borrar.
                let _ = Repo::at(&path).commit_all(&format!("{}: trabajo al retirarse", info.name));
                Repo::at(&info.root).worktree_remove(&path, true).ok()?;
            }
            let _ = Repo::at(&info.root).worktree_prune();
            Some(id)
        })
        .await
        .ok()
        .flatten();
        let result = self
            .writer
            .write(Box::new(move |t| {
                let now = now_ms();
                if let Some(id) = removed {
                    repo::set_worktree_status(t, id, "REMOVED", None, now)?;
                }
                Ok(repo::forget_agent(t, agent, now)?)
            }))
            .await;
        if let Err(e) = result {
            tracing::warn!(agent = %agent, error = %e, "no se pudo borrar la memoria del agente");
        } else if let Ok(mut q) = self.queued.lock() {
            q.remove(&agent);
        }
    }
}

fn keeps_its_memory(c: &rusqlite::Connection, agent: AgentId) -> bool {
    let Ok(a) = repo::get_agent(c, agent) else {
        return true;
    };
    let chat = repo::get_task(c, a.task_id).map_or(true, |t| t.code == repo::CHAT_TASK_CODE);
    let planner = a
        .worktree_id
        .and_then(|id| repo::get_worktree(c, id).ok())
        .is_some_and(|w| crate::plan::is_plan_only(Path::new(&w.path), a.task_id));
    let reviewed_or_gone = c
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM reviews WHERE target_agent_id = ?1 OR reviewer_agent_id = ?1)
                 OR EXISTS (SELECT 1 FROM agents WHERE id = ?1 AND archived_at IS NOT NULL)",
            [agent.to_string()],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(true);
    chat || planner || reviewed_or_gone
}

fn retiring(c: &rusqlite::Connection, agent: AgentId) -> Option<Retiring> {
    let a = repo::get_agent(c, agent).ok()?;
    let task = repo::get_task(c, a.task_id).ok()?;
    let project = repo::get_project(c, a.project_id).ok()?;
    let model = repo::runs_of(c, agent)
        .ok()
        .and_then(|r| r.last().map(|r| r.model_id.clone()))
        .unwrap_or_else(|| "—".into());
    let worktree = a
        .worktree_id
        .and_then(|id| repo::get_worktree(c, id).ok())
        .map(|w| (w.id, PathBuf::from(w.path), w.branch, w.base_ref));
    Some(Retiring {
        name: agent_name(a.number),
        title: task.title,
        model,
        root: PathBuf::from(project.root_path),
        worktree,
    })
}

/// Asuntos de los commits de la rama que no están en la base (los 5 más recientes).
fn commit_subjects(root: &Path, base: &str, branch: &str) -> Vec<String> {
    std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "log",
            "--format=%s",
            "-n",
            "5",
            &format!("{base}..{branch}"),
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn summary_line(info: &Retiring, outcome: &str, commits: &[String], now: i64) -> String {
    let branch = info
        .worktree
        .as_ref()
        .map_or(String::new(), |(_, _, b, _)| format!(" · rama `{b}`"));
    let work = if commits.is_empty() {
        " · sin commits".to_string()
    } else {
        format!(" · {}", commits.join("; "))
    };
    let title = info.title.replace('\n', " ");
    format!(
        "- {} · **{}** ({}) · {outcome} · {title}{branch}{work}\n",
        crate::export::stamp(now),
        info.name,
        info.model
    )
}

const HEADER: &str = "# Symphony · agentes\n\nCada agente que termina deja aquí una línea; su memoria se borra y su rama queda para integrarla.\n\n";

fn append_summary(root: &Path, line: &str) -> std::io::Result<()> {
    let dir = root.join(".symphony");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("SYMPHONY.md");
    let new = !path.exists();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    if new {
        f.write_all(HEADER.as_bytes())?;
    }
    f.write_all(line.as_bytes())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn la_linea_lleva_nombre_modelo_rama_y_commits_y_el_archivo_su_encabezado() {
        let dir = tempfile::tempdir().unwrap();
        let info = Retiring {
            name: "allegro".into(),
            title: "arreglar\nel login".into(),
            model: "openai/gpt-6".into(),
            root: dir.path().into(),
            worktree: Some((
                WorktreeId::new(),
                dir.path().join("wt"),
                "symphony/allegro".into(),
                "main".into(),
            )),
        };
        let line = summary_line(&info, "completado", &["fix: login".into()], 0);
        assert!(line.contains("**allegro** (openai/gpt-6) · completado · arreglar el login"));
        assert!(line.contains("rama `symphony/allegro` · fix: login"));
        append_summary(dir.path(), &line).unwrap();
        append_summary(dir.path(), &line).unwrap();
        let md = std::fs::read_to_string(dir.path().join(".symphony/SYMPHONY.md")).unwrap();
        assert_eq!(md.matches("# Symphony").count(), 1);
        assert_eq!(md.matches("**allegro**").count(), 2);
    }
}
