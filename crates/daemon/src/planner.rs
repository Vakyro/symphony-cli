//! Planeador (P19.S3): elige el mejor modelo planeador disponible y crea el agente que
//! produce el plan por fases con tareas.
//!
//! La elección reutiliza `routing::choose` con el profile [`PLANNER_PROFILE`] de P19.S2:
//! el router ya descarta los modelos sin créditos (`EXHAUSTED`/`AUTH_ERROR`) y, con
//! backend de decisión configurado (ADR-0024), `create_agent` pregunta una `Choice` entre
//! los elegibles y aplica la cascada. El agente arranca con el modelo elegido; su primera
//! sesión recibe las instrucciones del plan por fases (`plan::planning_prompt`, que aplica
//! el executor) y escribe `.symphony/plan/<task>.md`. Las fases siguientes las abre
//! `plan::advance_plan` y las dependencias entre tareas las resuelve el reactor de
//! `dependencies.rs`.

use crate::runtime::{CreateAgent, CreateError, Created, Execution, Runtime};

/// Profile con el que se elige el modelo planeador: el mejor razonamiento disponible
/// (perfiles `@best-*` de P19.S2). Solo entran modelos con créditos: el router los excluye.
pub const PLANNER_PROFILE: &str = "@best-reasoning";

impl Runtime {
    /// Crea el agente planeador de `req.title`: elige el modelo con `profile` (por defecto
    /// [`PLANNER_PROFILE`]) y arranca al agente con él. El planeador nunca es chat ni review:
    /// siempre planifica por fases, con las dependencias pedidas en `req.depends_on`.
    pub async fn create_planner(
        &self,
        mut req: CreateAgent,
        profile: Option<String>,
    ) -> Result<Created, CreateError> {
        req.execution = Execution::Profile(profile.unwrap_or_else(|| PLANNER_PROFILE.into()));
        req.chat = false;
        req.review = false;
        self.create_agent(req).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::health::HealthConfig;
    use std::path::PathBuf;
    use std::sync::Arc;
    use symphony_core::{ContextMode, FailoverPolicy, Health, ProviderState, QuotaCertainty};
    use symphony_object_store::ObjectStore;
    use symphony_store::Writer;
    use symphony_testkit::FakeAdapter;

    /// Dos proveedores READY con modelos de distinta familia y los 15 profiles sembrados.
    /// Igual que el fixture de `routing.rs`, con ids de modelo que `traits` distingue.
    fn seeded() -> rusqlite::Connection {
        let conn = symphony_store::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO providers (id, display_name, cli_name, adapter_mode, setup_state) VALUES
                 ('anthropic','Claude','claude','CLI','READY'),
                 ('openai','Codex','codex','CLI','READY');
             INSERT INTO models (id, provider_id, cli_model_id, display_name, discovered_at) VALUES
                 ('anthropic/claude-opus','anthropic','opus','Opus',0),
                 ('anthropic/claude-haiku','anthropic','haiku','Haiku',0),
                 ('openai/gpt-5.5','openai','gpt-5.5','GPT',0);",
        )
        .unwrap();
        crate::routing::bootstrap(&conn).unwrap();
        conn
    }

    fn exhaust(conn: &rusqlite::Connection, provider: &str) {
        symphony_store::health::ensure_account(conn, provider, 0).unwrap();
        symphony_store::health::put_health(
            conn,
            provider,
            None,
            &Health {
                state: ProviderState::Exhausted,
                certainty: QuotaCertainty::Unknown,
                remaining: None,
                retry_after_at: None,
                reset_at: Some(i64::MAX), // El reinicio no ha pasado: agotado vigente.
                evidence: None,
                updated_at: 0,
            },
        )
        .unwrap();
    }

    /// El profile del planeador es uno de los perfiles `@best-*` de P19.S2 y existe en la
    /// base sembrada: `routing::choose` lo acepta y puntúa con sus pesos.
    #[test]
    fn p19_planner_profile_existe_y_elige_el_mejor_razonamiento() {
        let conn = seeded();
        let has_adapter = |_: &str| true;
        let cfg = HealthConfig::default();
        let decision = crate::routing::choose(
            &conn,
            &has_adapter,
            &cfg,
            0,
            &crate::routing::Choose {
                profile: PLANNER_PROFILE.into(),
                task: Some("planifica la refactorización".into()),
                ..Default::default()
            },
        )
        .unwrap();
        // `@best-reasoning` deriva de `@reasoning`: Opus es la familia alta de razonamiento.
        assert_eq!(
            decision.selected.as_deref(),
            Some("anthropic/claude-opus"),
            "{}",
            decision.explanation
        );
    }

    /// Solo modelos con créditos: el mejor planeador agotado queda fuera y se elige el
    /// siguiente elegible (misma regla que P19.S2, ahora desde el profile del planeador).
    #[test]
    fn p19_planner_excluye_modelos_sin_creditos() {
        let conn = seeded();
        let has_adapter = |_: &str| true;
        let cfg = HealthConfig::default();
        exhaust(&conn, "anthropic");
        let decision = crate::routing::choose(
            &conn,
            &has_adapter,
            &cfg,
            0,
            &crate::routing::Choose {
                profile: PLANNER_PROFILE.into(),
                task: Some("planifica".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(decision.selected.as_deref(), Some("openai/gpt-5.5"));
        let opus = decision
            .evaluated
            .iter()
            .find(|e| e.model_id == "anthropic/claude-opus")
            .unwrap();
        assert!(!opus.eligible);
        assert_eq!(opus.reject, Some(symphony_core::RejectReason::Exhausted));
    }

    /// Sin ningún modelo elegible, `create_planner` devuelve `NoEligibleModel` nombrando el
    /// profile del planeador y con la explicación del router (nada de panics ni elección
    /// silenciosa).
    #[tokio::test]
    async fn p19_planner_sin_elegibles_devuelve_no_eligible_model() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let writer = Writer::start(&home.join("symphony.db")).unwrap();
        let bus = EventBus::new(writer.handle(), 16, ObjectStore::new(home.join("objects")));
        let adapter: Arc<dyn symphony_adapter_common::ProviderAdapter> =
            Arc::new(FakeAdapter::new(PathBuf::from("fake"), dir.path()));
        let runtime = Runtime::new(
            &home,
            writer.handle(),
            writer.reader().unwrap(),
            bus,
            vec![adapter],
            None,
        );
        let req = CreateAgent {
            project_root: dir.path().join("repo"),
            title: "Planificar la refactorización del router".into(),
            description: None,
            execution: Execution::DecideLater,
            failover: FailoverPolicy::Any,
            context_mode: ContextMode::Balanced,
            priority: 0,
            chat: false,
            depends_on: Vec::new(),
            review: false,
            plan_only: false,
        };
        let err = runtime.create_planner(req, None).await.unwrap_err();
        match err {
            CreateError::NoEligibleModel {
                profile,
                explanation,
                ..
            } => {
                assert_eq!(profile, PLANNER_PROFILE);
                assert!(
                    !explanation.is_empty(),
                    "la explicación del router llega al llamador"
                );
            }
            other => panic!("se esperaba NoEligibleModel, llegó {other:?}"),
        }
        writer.shutdown();
    }
}
