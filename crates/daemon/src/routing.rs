//! Routing en el daemon (P10.S4–S5): arma los candidatos desde la base, llama al router puro
//! (`symphony-router`) y guarda la decisión con todos los modelos evaluados (`/explain-route`).

use std::collections::HashMap;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use symphony_core::{AgentId, Health, RejectReason, RoutingDecisionId, RoutingTrigger, SpeedClass};
use symphony_decision::{
    Cascade, Decision as BackendDecision, DecisionModel, Question, Request as BackendRequest,
    cascade,
};
use symphony_router::{Candidate, Decision, Exclusion, Request, Weights, route};
use symphony_store::health as db;
use symphony_store::repo::RepoError;

use crate::health::HealthConfig;

/// Fallos de los últimos minutos que restan puntaje al modelo y a su proveedor.
pub const RECENT_FAILURES_WINDOW_MS: i64 = 30 * 60 * 1000;

/// Cómo elegir: el profile y lo que ya se probó o no se permite.
#[derive(Debug, Clone, Default)]
pub struct Choose {
    pub profile: String,
    pub excluded: Vec<Exclusion>,
    /// Política `SAME_PROVIDER`: solo modelos de este proveedor.
    pub only_provider: Option<String>,
    /// Rotación a propósito (umbral de contexto del chat): ni este proveedor ni este modelo.
    /// No son «descartados»: simplemente no compiten.
    pub skip_provider: Option<String>,
    pub skip_model: Option<String>,
    /// Elección manual del usuario: puede gastar la reserva de cuota.
    pub allow_reserve: bool,
    pub needed_context: Option<u64>,
    /// Texto de la tarea (P19.S2): resuelve `@automatic` y es el estado que ve el backend de
    /// decisión. Solo se toma al iniciar la sesión y al cambiar de modelo, nunca por mensaje.
    pub task: Option<String>,
    /// Backend de decisión (ADR-0024). `None` = router determinista solo.
    pub decide: Option<Arc<dyn DecisionModel + Send + Sync>>,
    /// Cuotas reales vigentes en memoria por proveedor (P22.A4).
    pub quotas: HashMap<String, crate::quotas::QuotaSnapshot>,
}

pub fn profile_weights(conn: &Connection, profile: &str) -> Result<Option<Weights>, RepoError> {
    let json: Option<String> = conn
        .query_row(
            "SELECT weights_json FROM profiles WHERE id = ?1",
            [profile],
            |r| r.get(0),
        )
        .optional()?;
    Ok(json.and_then(|j| Weights::from_json(&j)))
}

/// `(id, descripción, pesos en JSON)` de los profiles.
pub fn list_profiles(conn: &Connection) -> Result<Vec<(String, String, String)>, RepoError> {
    let mut stmt =
        conn.prepare("SELECT id, description, weights_json FROM profiles ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Todos los modelos conocidos, con lo que el router necesita saber de cada uno.
pub fn candidates(
    conn: &Connection,
    has_adapter: &dyn Fn(&str) -> bool,
    profile: &str,
    cfg: &HealthConfig,
    now: i64,
) -> Result<Vec<Candidate>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.provider_id, m.display_name, m.enabled, m.supports_tools, m.context_window,
                m.speed_class, p.setup_state, p.enabled, COALESCE(pm.base_score, 0.5),
                COALESCE(pm.sample_count, 0), COALESCE(pm.outcome_score_sum, 0.0)
         FROM models m
         JOIN providers p ON p.id = m.provider_id
         LEFT JOIN profile_models pm ON pm.model_id = m.id AND pm.profile_id = ?1
         ORDER BY m.id",
    )?;
    type Row = (
        String,
        String,
        String,
        bool,
        bool,
        Option<i64>,
        Option<String>,
        String,
        bool,
        f64,
        i64,
        f64,
    );
    let rows: Vec<Row> = stmt
        .query_map([profile], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get::<_, i64>(3)? == 1,
                r.get::<_, i64>(4)? == 1,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get::<_, i64>(8)? == 1,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
            ))
        })?
        .collect::<Result<_, _>>()?;

    // Fallos recientes: por modelo y a nivel proveedor (los que no son de un modelo).
    let failures = db::recent_failures_by_model(conn, now - RECENT_FAILURES_WINDOW_MS)?;
    let mut by_model: HashMap<String, u32> = HashMap::new();
    let mut by_provider: HashMap<String, u32> = HashMap::new();
    for (provider, model, n) in failures {
        match model {
            Some(m) => *by_model.entry(m).or_default() += n,
            None => *by_provider.entry(provider).or_default() += n,
        }
    }
    // Carga: agentes vivos por proveedor.
    let mut load: HashMap<String, u32> = HashMap::new();
    let mut live = conn.prepare(
        "SELECT provider_id, COUNT(DISTINCT agent_id) FROM agent_runs WHERE ended_at IS NULL GROUP BY provider_id",
    )?;
    for row in live.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (p, n) = row?;
        load.insert(p, u32::try_from(n).unwrap_or(u32::MAX));
    }
    let mut provider_health: HashMap<String, Health> = HashMap::new();

    let mut out = Vec::with_capacity(rows.len());
    for (id, provider, name, model_on, tools, window, speed, setup, provider_on, base, n, sum) in
        rows
    {
        let unavailable = if !model_on || !provider_on {
            Some(RejectReason::Disabled)
        } else {
            match setup.as_str() {
                "READY" if has_adapter(&provider) => None,
                "LOGIN_REQUIRED" => Some(RejectReason::Auth),
                _ => Some(RejectReason::Offline),
            }
        };
        let health = match provider_health.get(&provider) {
            Some(h) => h.clone(),
            None => {
                let h =
                    db::get_health(conn, &provider, None)?.unwrap_or_else(|| Health::unknown(now));
                provider_health.insert(provider.clone(), h.clone());
                h
            }
        };
        out.push(Candidate {
            model_health: db::get_health(conn, &provider, Some(&id))?,
            unavailable,
            supports_tools: tools,
            context_window: window.and_then(|w| u64::try_from(w).ok()),
            speed: speed.as_deref().and_then(|s| s.parse::<SpeedClass>().ok()),
            // El puntaje base, corregido por lo aprendido solo con las muestras mínimas (ADR-0016).
            base_score: symphony_core::learning::effective_score(base, n, sum),
            health,
            reserve: cfg.reserve_for(&provider),
            recent_failures: by_model.get(&id).copied().unwrap_or(0)
                + by_provider.get(&provider).copied().unwrap_or(0),
            load: load.get(&provider).copied().unwrap_or(0),
            model_id: id,
            display_name: name,
            provider_id: provider,
        });
    }
    Ok(out)
}

/// Pregunta al backend de decisión una `Choice` entre los elegibles y aplica la cascada
/// (ADR-0024): `Act` sustituye la elección; `Confirm` y `Escalate` (o cualquier error)
/// conservan el puntaje determinista del router.
fn apply_decision_backend(decision: &mut Decision, model: &dyn DecisionModel, task: &str) {
    let eligible: Vec<&str> = decision
        .evaluated
        .iter()
        .filter(|e| e.eligible)
        .map(|e| e.model_id.as_str())
        .collect();
    if eligible.len() < 2 {
        return; // Un solo elegible: la elección ya está hecha.
    }
    let request = BackendRequest {
        state: task.to_string(),
        questions: vec![Question::Choice {
            prompt: "Elige el modelo que ejecutará la tarea".into(),
            options: eligible.iter().map(|s| (*s).to_string()).collect(),
        }],
    };
    let result = model.decide(&request);
    if cascade(Some(&result)) != Cascade::Act {
        return;
    }
    if let Ok(validated) = &result
        && let Some(BackendDecision::Choice { index, .. }) = validated.decisions().first()
        && let Some(picked) = eligible.get(*index)
    {
        decision.selected = Some((*picked).to_string());
        decision.explanation = format!(
            "{}\nEl backend de decisión eligió {} (confianza alta).",
            decision.explanation, picked
        );
    }
}

/// Aplica cuotas reales vigentes en memoria sobre los candidatos antes de llamar al router puro
/// (P22.A4).
///
/// - Ollama es local y nunca se excluye ni modifica por cuota.
/// - `QuotaSource::Unknown` no altera la salud registrada en base.
/// - Cooldowns/errores vigentes (`AUTH_ERROR`, `OFFLINE`, `RATE_LIMITED`, `THROTTLED`) mandan.
/// - En elección automática (`!allow_reserve`), `< 10 %` restante en cualquier ventana aplicable
///   (respetando los grupos de Antigravity) o `exhausted` (`limit_reached` / workspace sin
///   créditos) marca al candidato como `EXHAUSTED` (y queda fuera también del backend de decisión).
/// - Con `>= 10 %` restante o en elección manual (`allow_reserve`), aporta la cuota real al puntaje.
fn apply_live_quotas(
    cands: &mut [Candidate],
    quotas: &HashMap<String, crate::quotas::QuotaSnapshot>,
    allow_reserve: bool,
    now: i64,
) {
    if quotas.is_empty() {
        return;
    }
    for cand in cands {
        if cand.provider_id == "ollama" {
            continue;
        }
        let Some(snap) = quotas.get(&cand.provider_id) else {
            continue;
        };
        if snap.source == crate::quotas::QuotaSource::Unknown && !snap.exhausted {
            continue;
        }
        let existing_state = cand.health.effective_state(now);
        let hard_cooldown = matches!(
            existing_state,
            symphony_core::ProviderState::AuthError
                | symphony_core::ProviderState::Offline
                | symphony_core::ProviderState::RateLimited
                | symphony_core::ProviderState::Throttled
        );
        let reset_ms = snap
            .tightest_reset_at(Some(&cand.model_id))
            .map(crate::health::epoch_ms)
            .filter(|t| *t > now);
        let rem_frac = snap
            .min_remaining_pct(Some(&cand.model_id))
            .map(|pct| (pct / 100.0).clamp(0.0, 1.0));

        if !allow_reserve && snap.is_blocked_for_auto(Some(&cand.model_id)) {
            if !hard_cooldown {
                cand.health.state = symphony_core::ProviderState::Exhausted;
                cand.health.certainty = symphony_core::QuotaCertainty::Known;
                cand.health.remaining = rem_frac.or(Some(0.0));
                cand.health.updated_at = now;
                cand.health.reset_at = reset_ms;
                cand.health.retry_after_at = reset_ms;
                cand.health.evidence = Some(
                    snap.exhausted_reason
                        .clone()
                        .unwrap_or_else(|| "cuota real < 10 % restante".to_string()),
                );
            }
        } else if let Some(rem) = rem_frac {
            cand.health.certainty = symphony_core::QuotaCertainty::Known;
            cand.health.remaining = Some(rem);
            cand.health.reset_at = reset_ms;
            cand.reserve = 0.0;
        }
    }
}

/// Elige un modelo para `choose.profile`. `Err(NotFound)` si el profile no existe.
pub fn choose(
    conn: &Connection,
    has_adapter: &dyn Fn(&str) -> bool,
    cfg: &HealthConfig,
    now: i64,
    c: &Choose,
) -> Result<Decision, RepoError> {
    // `@automatic` no es un profile de puntaje: el clasificador determinista lo resuelve a un
    // profile concreto según el texto de la tarea (P19.S2). Sin texto cae en `@code`.
    let resolved = if c.profile == "@automatic" {
        symphony_router::automatic_profile(c.task.as_deref())
    } else {
        c.profile.as_str()
    };
    let weights = profile_weights(conn, resolved)?.ok_or_else(|| RepoError::NotFound {
        entity: "profile",
        id: c.profile.clone(),
    })?;
    let mut cands = candidates(conn, has_adapter, resolved, cfg, now)?;
    apply_live_quotas(&mut cands, &c.quotas, c.allow_reserve, now);
    if let Some(only) = &c.only_provider {
        cands.retain(|m| &m.provider_id == only);
    }
    if let Some(skip) = &c.skip_provider {
        cands.retain(|m| &m.provider_id != skip);
    }
    if let Some(skip) = &c.skip_model {
        cands.retain(|m| &m.model_id != skip);
    }
    let mut decision = route(
        &cands,
        &Request {
            now,
            profile: resolved,
            weights,
            needed_context: c.needed_context,
            need_tools: true,
            allow_reserve: c.allow_reserve,
            excluded: &c.excluded,
        },
    );
    if let Some(model) = &c.decide {
        apply_decision_backend(
            &mut decision,
            model.as_ref(),
            c.task.as_deref().unwrap_or(""),
        );
    }
    Ok(decision)
}

/// Lo que identifica una decisión al guardarla.
pub struct NewDecision<'a> {
    pub agent: AgentId,
    pub trigger: RoutingTrigger,
    /// `None` en una elección exacta del usuario.
    pub profile: Option<&'a str>,
    /// Puede diferir del elegido por el router: una elección exacta del usuario.
    pub selected: Option<&'a str>,
    pub explanation: &'a str,
}

/// Guarda la decisión y todos los candidatos evaluados (con su motivo de descarte y factores).
pub fn persist(
    conn: &Connection,
    d: &NewDecision<'_>,
    decision: &Decision,
    now: i64,
) -> Result<RoutingDecisionId, RepoError> {
    let id = RoutingDecisionId::new();
    conn.execute(
        "INSERT INTO routing_decisions (id, agent_id, trigger, profile_id, selected_model_id, engine, explanation, decided_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'RULES', ?6, ?7)",
        params![
            id.to_string(),
            d.agent.to_string(),
            d.trigger.as_str(),
            d.profile,
            d.selected,
            d.explanation,
            now
        ],
    )?;
    for e in &decision.evaluated {
        let factors = e.eligible.then(|| {
            let map: serde_json::Map<String, serde_json::Value> = e
                .factors
                .iter()
                .map(|(k, v)| ((*k).to_string(), json!(((v * 1000.0).round()) / 1000.0)))
                .collect();
            serde_json::Value::Object(map).to_string()
        });
        conn.execute(
            "INSERT INTO routing_candidates (decision_id, model_id, eligible, reject_reason, score, factors_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id.to_string(),
                e.model_id,
                i64::from(e.eligible),
                e.reject.map(|r| r.as_str()),
                e.score,
                factors
            ],
        )?;
    }
    Ok(id)
}

/// Una decisión ya tomada que se guarda junto con el cambio que la origina (el run nuevo o la
/// espera del agente), en la misma escritura.
#[derive(Debug, Clone)]
pub struct Pending {
    pub decision: Decision,
    pub trigger: RoutingTrigger,
    /// `None` en una elección exacta del usuario.
    pub profile: Option<String>,
    pub selected: Option<String>,
    pub explanation: String,
}

impl Pending {
    /// Guarda la decisión y, si hay run, la ata a él.
    pub fn save(
        &self,
        conn: &Connection,
        agent: AgentId,
        run: Option<symphony_core::RunId>,
        now: i64,
    ) -> Result<(), RepoError> {
        let id = persist(
            conn,
            &NewDecision {
                agent,
                trigger: self.trigger,
                profile: self.profile.as_deref(),
                selected: self.selected.as_deref(),
                explanation: &self.explanation,
            },
            &self.decision,
            now,
        )?;
        if let Some(run) = run {
            set_run_decision(conn, run, id)?;
        }
        Ok(())
    }
}

/// Texto de una decisión cuando el usuario eligió el modelo a mano.
pub fn exact_explanation(model: &str, others: &str) -> String {
    format!(
        "Modelo exacto elegido por el usuario: {model}. Symphony no lo sustituye en silencio.\n\n{others}"
    )
}

/// Ata la decisión al run que arrancó con ella.
pub fn set_run_decision(
    conn: &Connection,
    run: symphony_core::RunId,
    decision: RoutingDecisionId,
) -> Result<(), RepoError> {
    conn.execute(
        "UPDATE agent_runs SET routing_decision_id = ?2 WHERE id = ?1",
        params![run.to_string(), decision.to_string()],
    )?;
    Ok(())
}

/// Lo que se sabe de cada decisión de un agente (más reciente primero): para `/explain-route`.
pub fn explain(
    conn: &Connection,
    agent: AgentId,
    limit: i64,
) -> Result<serde_json::Value, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT id, trigger, profile_id, selected_model_id, explanation, decided_at
         FROM routing_decisions WHERE agent_id = ?1 ORDER BY decided_at DESC, id DESC LIMIT ?2",
    )?;
    let decisions: Vec<(String, serde_json::Value)> = stmt
        .query_map(params![agent.to_string(), limit], |r| {
            let id: String = r.get(0)?;
            Ok((
                id.clone(),
                json!({
                    "id": id, "trigger": r.get::<_, String>(1)?, "profile": r.get::<_, Option<String>>(2)?,
                    "selected": r.get::<_, Option<String>>(3)?, "explanation": r.get::<_, Option<String>>(4)?,
                    "decided_at": r.get::<_, i64>(5)?,
                }),
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, mut d) in decisions {
        let mut cs = conn.prepare(
            "SELECT model_id, eligible, reject_reason, score, factors_json FROM routing_candidates
             WHERE decision_id = ?1 ORDER BY eligible DESC, score DESC, model_id",
        )?;
        d["candidates"] = json!(
            cs.query_map([&id], |r| {
                Ok(json!({
                    "model_id": r.get::<_, String>(0)?,
                    "eligible": r.get::<_, i64>(1)? == 1,
                    "reject_reason": r.get::<_, Option<String>>(2)?,
                    "score": r.get::<_, Option<f64>>(3)?,
                    "factors": r.get::<_, Option<String>>(4)?
                        .and_then(|f| serde_json::from_str::<serde_json::Value>(&f).ok()),
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?
        );
        out.push(d);
    }
    Ok(json!(out))
}

// --- puntajes iniciales (bootstrap, editables) -------------------------------------------

/// Orden de los profiles de `002_health.sql`, `008_work_kinds.sql` y `009_p19_profiles.sql`.
const PROFILES: [&str; 15] = [
    "@code",
    "@debug",
    "@fast",
    "@reasoning",
    "@docs",
    "@review",
    "@conserve",
    "@write",
    "@media",
    "@research",
    "@best-coding",
    "@best-reasoning",
    "@fastest",
    "@cheap",
    "@automatic",
];

struct Traits {
    window: Option<i64>,
    speed: Option<SpeedClass>,
    scores: [f64; 15],
}

/// Metadata aproximada por familia de modelo. Son puntos de partida editables, no verdades:
/// los números salen de lo que cada familia hace bien (IDEA §5.7: «score bootstrap»).
fn traits(model_id: &str) -> Traits {
    let id = model_id.to_lowercase();
    let has = |s: &str| id.contains(s);
    //            code  debug fast  reason docs  review conserve
    let (window, speed, base): (Option<i64>, Option<SpeedClass>, [f64; 7]) =
        if id.starts_with("ollama/") {
            // Modelos locales en Ollama: sin costo ni cuota externa, rápidos para tareas ligeras
            // (`@cheap` / `@fast`), pero con capacidad baja frente a modelos grandes (P22.A1).
            (
                None,
                Some(SpeedClass::Fast),
                [0.35, 0.35, 0.85, 0.3, 0.45, 0.35, 0.95],
            )
        } else if has("opus") || has("fable") {
            (
                Some(200_000),
                Some(SpeedClass::Slow),
                [0.95, 0.95, 0.3, 1.0, 0.8, 0.95, 0.3],
            )
        } else if has("sonnet") {
            (
                Some(200_000),
                Some(SpeedClass::Medium),
                [0.9, 0.9, 0.6, 0.85, 0.85, 0.9, 0.6],
            )
        } else if has("haiku") {
            (
                Some(200_000),
                Some(SpeedClass::Fast),
                [0.6, 0.6, 0.9, 0.5, 0.7, 0.6, 0.95],
            )
        } else if has("astra") {
            // La familia más alta de OpenAI (GPT-6 Astra): lenta y la mejor en código y razonamiento.
            (
                None,
                Some(SpeedClass::Slow),
                [0.97, 0.97, 0.4, 0.98, 0.9, 0.95, 0.4],
            )
        } else if has("argon") {
            // Gemini 4 Argon: la familia alta de Google (ventana de 1M como el resto de Gemini).
            (
                Some(1_000_000),
                Some(SpeedClass::Slow),
                [0.9, 0.9, 0.5, 0.9, 0.85, 0.85, 0.55],
            )
        } else if has("gpt-oss") {
            (
                None,
                Some(SpeedClass::Medium),
                [0.6, 0.6, 0.7, 0.55, 0.65, 0.6, 0.85],
            )
        } else if has("sol") {
            (
                None,
                Some(SpeedClass::Slow),
                [0.95, 0.95, 0.5, 0.95, 0.85, 0.9, 0.5],
            )
        } else if has("terra") || has("gpt-5.5") {
            (
                None,
                Some(SpeedClass::Medium),
                [0.85, 0.85, 0.6, 0.85, 0.85, 0.85, 0.7],
            )
        } else if has("luna") {
            (
                None,
                Some(SpeedClass::Fast),
                [0.65, 0.65, 0.9, 0.55, 0.7, 0.6, 0.95],
            )
        } else if has("gemini") && has("pro") {
            (
                Some(1_000_000),
                Some(SpeedClass::Slow),
                [0.85, 0.85, 0.5, 0.85, 0.85, 0.8, 0.6],
            )
        } else if has("gemini") && has("flash") && has("high") {
            (
                Some(1_000_000),
                Some(SpeedClass::Medium),
                [0.7, 0.7, 0.85, 0.6, 0.75, 0.65, 0.9],
            )
        } else if has("gemini") && has("flash") {
            (
                Some(1_000_000),
                Some(SpeedClass::Fast),
                [0.6, 0.6, 0.95, 0.5, 0.7, 0.55, 0.95],
            )
        } else if has("moonshot") || has("kimi") {
            (
                None,
                Some(SpeedClass::Medium),
                [0.7, 0.7, 0.6, 0.7, 0.7, 0.65, 0.8],
            )
        } else if has("opencode") {
            // Varias familias detrás de un mismo CLI, muchas gratuitas: sin evidencia de calidad
            // todavía (ADR-0012), puntajes neutros por debajo de Claude y Codex y barato para
            // `@conserve`.
            (
                None,
                Some(SpeedClass::Medium),
                [0.55, 0.55, 0.7, 0.55, 0.6, 0.55, 0.9],
            )
        } else if has("github") {
            (
                None,
                Some(SpeedClass::Medium),
                [0.75, 0.75, 0.6, 0.7, 0.75, 0.7, 0.8],
            )
        } else {
            (None, None, [0.5; 7])
        };
    // Los profiles de trabajo que no es código (ADR-0020) parten de lo que cada modelo ya hace
    // bien: escribir como en `@docs`, investigar como en `@reasoning` y orquestar herramientas
    // multimedia entre código y documentos. Los de orquestación automática (P19.S2) derivan del
    // objetivo que representan: programar/razonar como los perfiles clásicos, velocidad como
    // `@fast`, barato como `@conserve` (la cuota escasa pesa) y `@automatic` parte de `@code`
    // (su profile real lo elige el clasificador por tarea en el router). Puntos de partida
    // editables, como el resto.
    let [code, debug, fast, reason, docs, review, conserve] = base;
    let scores = [
        code,
        debug,
        fast,
        reason,
        docs,
        review,
        conserve,
        docs,
        f64::midpoint(code, docs),
        reason,
        code,
        reason,
        fast,
        conserve,
        code,
    ];
    Traits {
        window,
        speed,
        scores,
    }
}

/// Completa lo que falte de cada modelo (ventana, velocidad) y siembra `profile_models`. No
/// pisa nada que ya tenga valor: lo que el usuario edite se respeta.
pub fn bootstrap(conn: &Connection) -> Result<(), RepoError> {
    let mut stmt = conn.prepare("SELECT id FROM models")?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in ids {
        let t = traits(&id);
        conn.execute(
            "UPDATE models SET context_window = COALESCE(context_window, ?2), speed_class = COALESCE(speed_class, ?3) WHERE id = ?1",
            params![id, t.window, t.speed.map(|s| s.as_str())],
        )?;
        for (profile, score) in PROFILES.iter().zip(t.scores) {
            conn.execute(
                "INSERT OR IGNORE INTO profile_models (profile_id, model_id, base_score) VALUES (?1, ?2, ?3)",
                params![profile, id, score],
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{Choose, choose, traits};
    use crate::health::HealthConfig;
    use rusqlite::Connection;
    use std::sync::Arc;
    use symphony_core::{Health, ProviderState, QuotaCertainty};
    use symphony_decision::{
        Decision as BackendDecision, DecisionModel, Error as BackendError, Question, Request,
        ValidatedDecisions,
    };

    /// Los modelos de P15.5.S1 no caen en el puntaje neutro (0,5) de «familia desconocida».
    #[test]
    fn new_model_families_have_their_own_scores() {
        for id in [
            "openai/gpt-6-astra",
            "openai/gpt-6.1-sol",
            "google/gemini-4-argon-high",
            "opencode/opencode-go:gpt-oss-120b",
            "moonshot/k3.1-pro",
        ] {
            assert_ne!(traits(id).scores, [0.5; 15], "{id}");
        }
        // Astra es la cima: supera a Sol en código.
        assert!(traits("openai/gpt-6-astra").scores[0] > traits("openai/gpt-6-sol").scores[0]);
        // Ollama entra como local rápido y barato (`@fast`/`@cheap`), con capacidad baja en código.
        let ollama = traits("ollama/gemma3:1b");
        assert_eq!(ollama.speed, Some(symphony_core::SpeedClass::Fast));
        assert!(ollama.scores[2] >= 0.8); // @fast
        assert!(ollama.scores[13] >= 0.9); // @cheap
        assert!(ollama.scores[0] < traits("openai/gpt-5.5").scores[0]); // @code
    }

    /// Dos proveedores READY con modelos de distinta familia (lento/bueno vs rápido) y los
    /// `profile_models` de los 15 profiles sembrados.
    fn seeded() -> Connection {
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
        super::bootstrap(&conn).unwrap();
        conn
    }

    fn exhaust(conn: &Connection, provider: &str) {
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

    /// `@automatic` se resuelve con el clasificador determinista según el texto de la tarea y
    /// luego puntúa como el profile concreto (P19.S2).
    #[test]
    fn p19_automatic_resuelve_profile_segun_la_tarea() {
        let conn = seeded();
        let has_adapter = |_: &str| true;
        let cfg = HealthConfig::default();
        let pick = |task: Option<&str>| {
            choose(
                &conn,
                &has_adapter,
                &cfg,
                0,
                &Choose {
                    profile: "@automatic".into(),
                    task: task.map(str::to_string),
                    ..Default::default()
                },
            )
            .unwrap()
            .selected
        };
        // «investiga»/«reason» → `@reasoning` → Opus es la familia alta.
        assert_eq!(
            pick(Some("investiga la arquitectura del router")),
            Some("anthropic/claude-opus".to_string())
        );
        // «typo»/«rápido» → `@fast` → Haiku es la familia rápida.
        assert_eq!(
            pick(Some("arregla el typo rápido")),
            Some("anthropic/claude-haiku".to_string())
        );
        // Sin texto cae en `@code`, donde Opus puntúa más alto.
        assert_eq!(pick(None), Some("anthropic/claude-opus".to_string()));
        // El perfil nuevo `@best-reasoning` existe y puntúa como `@reasoning`.
        assert_eq!(
            choose(
                &conn,
                &has_adapter,
                &cfg,
                0,
                &Choose {
                    profile: "@best-reasoning".into(),
                    task: Some("reason about the design".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .selected,
            Some("anthropic/claude-opus".to_string())
        );
    }

    /// Ningún elegible: un proveedor `EXHAUSTED` queda fuera aunque su `base_score` sea el más
    /// alto (solo entran modelos con créditos).
    #[test]
    fn p19_choose_excluye_modelos_sin_creditos() {
        let conn = seeded();
        let has_adapter = |_: &str| true;
        let cfg = HealthConfig::default();
        exhaust(&conn, "anthropic");
        let decision = choose(
            &conn,
            &has_adapter,
            &cfg,
            0,
            &Choose {
                profile: "@best-coding".into(),
                task: Some("implementa el perfil".into()),
                ..Default::default()
            },
        )
        .unwrap();
        // Anthropic agotado: gana el de OpenAI pese a que Opus puntúa más en código.
        assert_eq!(decision.selected.as_deref(), Some("openai/gpt-5.5"));
        let opus = decision
            .evaluated
            .iter()
            .find(|e| e.model_id == "anthropic/claude-opus")
            .unwrap();
        assert!(!opus.eligible);
        assert_eq!(opus.reject, Some(symphony_core::RejectReason::Exhausted));
    }

    /// Backend de decisión en memoria: `pick` fija la opción elegida y `confidence` la cascada.
    struct FakeBackend {
        pick: usize,
        confidence: f64,
        fail: bool,
    }

    impl DecisionModel for FakeBackend {
        fn decide(&self, request: &Request) -> Result<ValidatedDecisions, BackendError> {
            if self.fail {
                return Err(BackendError::Invalid("backend caído".into()));
            }
            let Question::Choice { options, .. } = &request.questions[0] else {
                panic!("se esperaba una Choice");
            };
            let mut probabilities = vec![0.0; options.len()];
            probabilities[self.pick] = self.confidence;
            probabilities[1 - self.pick] = 1.0 - self.confidence;
            ValidatedDecisions::new(
                request,
                vec![BackendDecision::Choice {
                    index: self.pick,
                    probabilities,
                }],
            )
        }
    }

    /// Con backend configurado: `Act` (confianza > 0,9) usa la elección del backend entre los
    /// elegibles; `Confirm`/`Escalate` y los errores conservan el puntaje determinista.
    #[test]
    fn p19_backend_de_decision_aplica_la_cascada() {
        let conn = seeded();
        let has_adapter = |_: &str| true;
        let cfg = HealthConfig::default();
        // Determinista: `@reasoning` elige Opus. El backend prefiere a GPT con confianza alta.
        let with = |backend: Arc<dyn DecisionModel + Send + Sync>| {
            choose(
                &conn,
                &has_adapter,
                &cfg,
                0,
                &Choose {
                    profile: "@reasoning".into(),
                    task: Some("analiza el fallback".into()),
                    decide: Some(backend),
                    ..Default::default()
                },
            )
            .unwrap()
            .selected
        };
        // Act: la elección del backend sustituye al puntaje del router.
        assert_eq!(
            with(Arc::new(FakeBackend {
                pick: 1,
                confidence: 0.95,
                fail: false,
            })),
            Some("openai/gpt-5.5".to_string())
        );
        // Confirm (0,6–0,9) y Escalate (< 0,6): el router determinista decide.
        for confidence in [0.8, 0.5] {
            assert_eq!(
                with(Arc::new(FakeBackend {
                    pick: 1,
                    confidence,
                    fail: false,
                })),
                Some("anthropic/claude-opus".to_string())
            );
        }
        // Un error del backend conserva el fallback determinista.
        assert_eq!(
            with(Arc::new(FakeBackend {
                pick: 1,
                confidence: 1.0,
                fail: true,
            })),
            Some("anthropic/claude-opus".to_string())
        );
    }

    #[test]
    fn p22_live_quota_below_10pct_excludes_auto_but_allows_10pct_and_manual() {
        use crate::quotas::{QuotaSnapshot, QuotaSource, QuotaWindow};
        use std::collections::HashMap;
        use symphony_core::RejectReason;

        let conn = seeded();
        let has_adapter = |_: &str| true;
        let cfg = HealthConfig::default();

        let mk_snap = |provider: &str, used_pct: f64| QuotaSnapshot {
            provider: provider.into(),
            windows: vec![QuotaWindow {
                label: "5h".into(),
                used_pct,
                resets_at: Some(1_800_000_000),
                group: None,
            }],
            fetched_at: 1_796_880_000,
            source: QuotaSource::Live,
            exhausted: false,
            exhausted_reason: None,
        };

        // Anthropic con 9 % restante (91 % usado): excluido como EXHAUSTED en automático.
        let mut quotas = HashMap::new();
        quotas.insert("anthropic".into(), mk_snap("anthropic", 91.0));
        quotas.insert("openai".into(), mk_snap("openai", 20.0));
        let decision = choose(
            &conn,
            &has_adapter,
            &cfg,
            1_796_880_000_000,
            &Choose {
                profile: "@code".into(),
                quotas: quotas.clone(),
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
        assert_eq!(opus.reject, Some(RejectReason::Exhausted));

        // En elección manual (`allow_reserve = true`), el 9 % no se bloquea.
        let manual = choose(
            &conn,
            &has_adapter,
            &cfg,
            1_796_880_000_000,
            &Choose {
                profile: "@code".into(),
                allow_reserve: true,
                quotas,
                ..Default::default()
            },
        )
        .unwrap();
        let opus_manual = manual
            .evaluated
            .iter()
            .find(|e| e.model_id == "anthropic/claude-opus")
            .unwrap();
        assert!(opus_manual.eligible);

        // Con exactamente 10 % restante (90 % usado): todavía elegible (pese a reserve = 0.20).
        let mut at_ten = HashMap::new();
        at_ten.insert("anthropic".into(), mk_snap("anthropic", 90.0));
        let decision_ten = choose(
            &conn,
            &has_adapter,
            &cfg,
            1_796_880_000_000,
            &Choose {
                profile: "@code".into(),
                quotas: at_ten,
                ..Default::default()
            },
        )
        .unwrap();
        let opus_ten = decision_ten
            .evaluated
            .iter()
            .find(|e| e.model_id == "anthropic/claude-opus")
            .unwrap();
        assert!(opus_ten.eligible);
    }

    #[test]
    fn p22_live_quota_respects_antigravity_groups_codex_credits_and_ollama_exemption() {
        use crate::quotas::{QuotaSnapshot, QuotaSource, QuotaWindow, antigravity, codex};
        use std::collections::HashMap;
        use symphony_core::RejectReason;

        let conn = symphony_store::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO providers (id, display_name, cli_name, adapter_mode, setup_state) VALUES
                 ('openai','Codex','codex','CLI','READY'),
                 ('google','Antigravity','agy','CLI','READY'),
                 ('ollama','Ollama','ollama','CLI','READY');
             INSERT INTO models (id, provider_id, cli_model_id, display_name, discovered_at) VALUES
                 ('openai/gpt-6-astra','openai','gpt-6-astra','Astra',0),
                 ('google/gemini-4-argon-high','google','gemini-4-argon-high','Argon',0),
                 ('google/claude-opus-4','google','claude-opus-4','AGY Opus',0),
                 ('ollama/gemma3:1b','ollama','gemma3:1b','Gemma3',0);",
        )
        .unwrap();
        super::bootstrap(&conn).unwrap();

        let has_adapter = |_: &str| true;
        let cfg = HealthConfig::default();

        // Codex declara el workspace sin créditos → EXHAUSTED.
        let codex_snap = codex::parse_response(
            r#"{"id":2,"result":{"ordinaryUsageAllowed":false,"rateLimits":{
                "primary":{"usedPercent":0,"windowDurationMins":300},
                "rateLimitReachedType":"workspace_owner_credits_depleted"}}}"#,
            100,
        )
        .unwrap();
        // Antigravity: Gemini Models al 5 % restante (bloqueado), Claude and GPT al 89 % (libre).
        let agy_snap = antigravity::parse_output(
            r#"{
                "status": "SUCCESS",
                "response": "Gemini Models\tFive Hour Limit Remaining\t5%\t2026-12-10T07:34:42Z\nClaude and GPT models\tWeekly Limit Remaining\t89%\t2026-12-11T04:29:32Z\n"
            }"#,
            100,
        )
        .unwrap();
        // Ollama con snapshot artificial al 100 % usado: jamás se excluye.
        let ollama_snap = QuotaSnapshot {
            provider: "ollama".into(),
            windows: vec![QuotaWindow {
                label: "local".into(),
                used_pct: 100.0,
                resets_at: None,
                group: None,
            }],
            fetched_at: 100,
            source: QuotaSource::Live,
            exhausted: true,
            exhausted_reason: Some("ignorable".into()),
        };

        let mut quotas = HashMap::new();
        quotas.insert("openai".into(), codex_snap);
        quotas.insert("google".into(), agy_snap);
        quotas.insert("ollama".into(), ollama_snap);

        let decision = choose(
            &conn,
            &has_adapter,
            &cfg,
            100_000,
            &Choose {
                profile: "@code".into(),
                quotas,
                ..Default::default()
            },
        )
        .unwrap();

        let eval = |id: &str| {
            decision
                .evaluated
                .iter()
                .find(|e| e.model_id == id)
                .unwrap()
        };
        assert_eq!(
            eval("openai/gpt-6-astra").reject,
            Some(RejectReason::Exhausted)
        );
        assert_eq!(
            eval("google/gemini-4-argon-high").reject,
            Some(RejectReason::Exhausted)
        );
        assert!(eval("google/claude-opus-4").eligible);
        assert!(eval("ollama/gemma3:1b").eligible);
        assert_eq!(decision.selected.as_deref(), Some("google/claude-opus-4"));
    }
}
