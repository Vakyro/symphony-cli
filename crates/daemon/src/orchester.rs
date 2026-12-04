//! `/orchester` (P19.S5): del mensaje del usuario a un plan aprobado y un lote de agentes.
//!
//! 1. `plan`: un agente planeador (`@best-reasoning`, P19.S3) que SOLO escribe el plan por fases
//!    con tareas e ids (`plan_only`: no ejecuta nada).
//! 2. `status`: estado del planeador y, cuando terminó, el plan leído más la delegación por tarea
//!    (qué profile y qué esfuerzo, P19.S4) para que el usuario lo revise.
//! 3. `launch`: con el plan aprobado, un lote con un agente por tarea, cada uno con el profile
//!    que se le mostró (`batch.create` + delegaciones).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use symphony_core::{AgentId, ContextMode, FailoverPolicy};
use symphony_scheduler::Plan;
use symphony_store::repo;

use crate::batch::{BatchCreated, BatchRequest, plan_tasks};
use crate::delegation::{Delegation, Effort};
use crate::runtime::{CreateAgent, CreateError, Created, Execution, Runtime};

/// Lo que el cliente necesita para mostrar el plan y pedir la aprobación.
#[derive(Debug, Clone)]
pub struct OrchesterStatus {
    pub state: String,
    pub reason: Option<String>,
    /// Plan listo para aprobar: el planeador terminó y el plan es válido.
    pub ready: bool,
    pub error: Option<String>,
    pub plan: Option<Plan>,
    pub text: Option<String>,
}

/// Lee y valida el plan escrito por el planeador (`None` si falta o es inválido).
fn read_plan_text(worktree: &Path, task: symphony_core::TaskId) -> Option<(String, Plan)> {
    let text = std::fs::read_to_string(crate::plan::plan_file(worktree, task)).ok()?;
    let plan = Plan::parse(&text);
    plan.validate().ok()?;
    Some((text, plan))
}

impl Runtime {
    /// Crea el planeador de `/orchester`. Devuelve el agente a seguir con [`Self::orchester_status`].
    pub async fn orchester_plan(
        &self,
        project_root: PathBuf,
        message: String,
        profile: Option<String>,
    ) -> Result<Created, CreateError> {
        self.create_planner(
            CreateAgent {
                project_root,
                title: message,
                description: None,
                execution: Execution::DecideLater,
                failover: FailoverPolicy::Any,
                context_mode: ContextMode::Balanced,
                priority: 0,
                chat: false,
                depends_on: Vec::new(),
                review: false,
                plan_only: true,
            },
            profile,
        )
        .await
    }

    fn planner_worktree(&self, agent: AgentId) -> Result<(repo::Agent, PathBuf), String> {
        let conn = self
            .reader
            .lock()
            .map_err(|_| "lector ocupado".to_string())?;
        let a = repo::get_agent(&conn, agent).map_err(|e| e.to_string())?;
        let wt = a
            .worktree_id
            .ok_or_else(|| "el planeador no tiene worktree".to_string())?;
        let path = repo::get_worktree(&conn, wt)
            .map_err(|e| e.to_string())?
            .path;
        Ok((a, PathBuf::from(path)))
    }

    pub fn orchester_status(&self, agent: AgentId) -> Result<OrchesterStatus, String> {
        let (a, worktree) = self.planner_worktree(agent)?;
        let state = a.state.as_str().to_string();
        let plan = read_plan_text(&worktree, a.task_id);
        let done = state == "COMPLETED";
        let error = match (&plan, state.as_str()) {
            (None, "COMPLETED") => {
                Some("el planeador terminó sin escribir un plan válido".to_string())
            }
            (_, "FAILED" | "CANCELLED") => Some(
                a.state_reason
                    .clone()
                    .unwrap_or_else(|| format!("el planeador quedó en {state}")),
            ),
            _ => None,
        };
        Ok(OrchesterStatus {
            reason: a.state_reason,
            ready: done && plan.is_some(),
            error,
            text: plan.as_ref().map(|(t, _)| t.clone()),
            plan: plan.map(|(_, p)| p),
            state,
        })
    }

    /// Delegación por tarea del plan del planeador `agent` (para mostrarla antes de aprobar).
    pub async fn orchester_delegation(
        &self,
        agent: AgentId,
        effort: Option<Effort>,
    ) -> Result<(Plan, HashMap<String, Delegation>), String> {
        let (a, worktree) = self.planner_worktree(agent)?;
        let (_, plan) = read_plan_text(&worktree, a.task_id).ok_or("el plan aún no está listo")?;
        let delegations = self.delegate_tasks(plan_tasks(&plan), effort).await;
        Ok((plan, delegations))
    }

    /// Lanza el lote del plan aprobado. `delegations` es lo que el usuario vio; si viene vacío se
    /// calcula ahora.
    pub async fn orchester_launch(
        &self,
        agent: AgentId,
        project_root: PathBuf,
        title: Option<String>,
        mut delegations: HashMap<String, Delegation>,
        effort: Option<Effort>,
        max_parallel: Option<usize>,
    ) -> Result<BatchCreated, String> {
        let (a, worktree) = self.planner_worktree(agent)?;
        if a.state.as_str() != "COMPLETED" {
            return Err(format!(
                "el planeador sigue en {}: espera a que termine el plan",
                a.state.as_str()
            ));
        }
        let (text, plan) =
            read_plan_text(&worktree, a.task_id).ok_or("el plan no existe o es inválido")?;
        if delegations.is_empty() {
            delegations = self.delegate_tasks(plan_tasks(&plan), effort).await;
        }
        self.batch_create(BatchRequest {
            project_root,
            title: title
                .filter(|t| !t.trim().is_empty())
                .or_else(|| Some(plan.title.clone()).filter(|t| !t.is_empty()))
                .unwrap_or_else(|| "Orchester".to_string()),
            plan: text,
            execution: Execution::DecideLater,
            max_parallel,
            failover: FailoverPolicy::Any,
            context_mode: ContextMode::Balanced,
            delegations,
        })
        .await
    }
}

/// JSON de una delegación para los clientes.
pub fn delegation_json(id: &str, d: &Delegation) -> Value {
    json!({
        "id": id,
        "profile": d.profile,
        "effort": d.effort.label(),
        "confidence": d.confidence,
        "by_model": d.by_model,
        "confirm": d.confirm,
    })
}

/// Delegación aprobada que manda el cliente: `[{id, profile, effort}]`.
pub fn parse_delegations(rows: &Value) -> Result<HashMap<String, Delegation>, String> {
    let Some(rows) = rows.as_array() else {
        return Ok(HashMap::new());
    };
    let mut out = HashMap::new();
    for r in rows {
        let id = r
            .get("id")
            .and_then(Value::as_str)
            .ok_or("delegación sin `id`")?;
        let profile = r
            .get("profile")
            .and_then(Value::as_str)
            .filter(|p| p.starts_with('@'))
            .ok_or_else(|| format!("delegación de `{id}` sin profile `@...`"))?;
        let effort = r
            .get("effort")
            .and_then(Value::as_str)
            .and_then(Effort::parse)
            .unwrap_or(Effort::Produced);
        out.insert(
            id.to_string(),
            Delegation {
                profile: profile.to_string(),
                effort,
                confidence: None,
                by_model: false,
                confirm: false,
            },
        );
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn delegaciones_aprobadas_se_parsean_y_validan() {
        let ok = parse_delegations(&json!([
            {"id": "A1", "profile": "@cheap", "effort": "barato"},
            {"id": "A2", "profile": "@best-reasoning"}
        ]))
        .unwrap();
        assert_eq!(ok["A1"].effort, Effort::Cheap);
        assert_eq!(ok["A2"].effort, Effort::Produced);
        assert!(parse_delegations(&json!([{"id": "A1", "profile": "claude/opus"}])).is_err());
        assert!(parse_delegations(&json!([{"profile": "@cheap"}])).is_err());
        assert!(parse_delegations(&Value::Null).unwrap().is_empty());
    }

    #[test]
    fn el_prompt_del_planeador_solo_planifica() {
        let p = crate::plan::plan_only_prompt("Arreglar tokens", symphony_core::TaskId::new(), 2);
        assert!(p.starts_with("Arreglar tokens"));
        assert!(p.contains("SOLO planificas") && p.contains("NO ejecutes"));
        assert!(p.contains(".symphony/plan/") && p.contains("(needs: A1)"));
        assert!(!p.contains("Ejecuta SOLO la fase 1"));
        // `without_instructions` sigue separando la tarea de las reglas (handoffs).
        assert_eq!(crate::plan::without_instructions(&p), "Arreglar tokens");
    }

    #[test]
    fn el_plan_del_planeador_se_lee_solo_si_es_valido() {
        let dir = tempfile::tempdir().unwrap();
        let task = symphony_core::TaskId::new();
        assert!(read_plan_text(dir.path(), task).is_none());
        let file = crate::plan::plan_file(dir.path(), task);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            "# Plan: x\n## Fase 1: a\n- [ ] [A1] hacer\n- [ ] [A2] otra (needs: A1)\n",
        )
        .unwrap();
        let (_, plan) = read_plan_text(dir.path(), task).unwrap();
        assert_eq!(plan_tasks(&plan).len(), 2);
        // dependencia inexistente: inválido
        std::fs::write(
            &file,
            "# Plan: x\n## Fase 1: a\n- [ ] [A1] hacer (needs: Z9)\n",
        )
        .unwrap();
        assert!(read_plan_text(dir.path(), task).is_none());
    }
}
