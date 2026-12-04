//! Delegación (P19.S4): a cada tarea del plan, el profile (modelo) que mejor encaja y el
//! *effort* con que se hace.
//!
//! El modelo de decisión (Laya, ADR-0024) responde dos preguntas por tarea en una sola llamada:
//! el tipo de trabajo (`Choice`) y el esfuerzo (`Score` de 3 niveles). Cada respuesta pasa por la
//! cascada: con confianza ≥ 0.6 se usa (entre 0.6 y 0.9 queda marcada «a confirmar»: el usuario
//! la ve en el plan que aprueba antes de lanzar); por debajo, o sin backend, o ante cualquier
//! error, decide el clasificador determinista. El effort pedido por el usuario manda sobre ambos.

use std::collections::HashMap;

use symphony_decision::{
    Cascade, Decision, DecisionModel, Error as DecisionError, Question, Request,
    ValidatedDecisions, cascade,
};

use crate::runtime::Runtime;

/// Tres niveles bastan (decisión 40 de Leo): barato, producido y razonado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    Cheap,
    Produced,
    Reasoned,
}

impl Effort {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "barato" | "cheap" | "bajo" | "low" => Some(Self::Cheap),
            "producido" | "produced" | "medio" | "medium" => Some(Self::Produced),
            "razonado" | "reasoned" | "alto" | "high" => Some(Self::Reasoned),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cheap => "barato",
            Self::Produced => "producido",
            Self::Reasoned => "razonado",
        }
    }

    fn from_level(level: usize) -> Self {
        match level {
            0 => Self::Cheap,
            1 => Self::Produced,
            _ => Self::Reasoned,
        }
    }

    /// Lo que se le dice al agente para que el effort cambie cómo trabaja, no solo con qué modelo.
    pub fn instruction(self) -> &'static str {
        match self {
            Self::Cheap => {
                "Esfuerzo: barato. Resuelve de forma directa y breve; no explores más de lo necesario."
            }
            Self::Produced => {
                "Esfuerzo: producido. Implementa con calidad de producción y verifica con pruebas."
            }
            Self::Reasoned => {
                "Esfuerzo: razonado. Analiza las alternativas antes de editar y justifica las decisiones."
            }
        }
    }
}

/// Tipos de trabajo que distingue el modelo de decisión: (profile base, texto que lee el modelo).
const KINDS: [(&str, &str); 4] = [
    ("@code", "@code: escribir o modificar código"),
    ("@reasoning", "@reasoning: investigar, analizar o depurar"),
    ("@fast", "@fast: cambio trivial o mecánico"),
    ("@docs", "@docs: documentación, redacción o traducción"),
];

/// Profile de la tarea según su tipo y su esfuerzo. Los extremos mandan: lo barato va a
/// `@cheap` y lo razonado a `@best-reasoning`; lo demás depende del tipo.
pub fn profile_for(kind: &str, effort: Effort) -> &'static str {
    match (effort, kind) {
        (Effort::Cheap, _) => "@cheap",
        (Effort::Reasoned, _) => "@best-reasoning",
        (Effort::Produced, "@reasoning") => "@reasoning",
        (Effort::Produced, "@fast") => "@fastest",
        (Effort::Produced, "@docs") => "@docs",
        (Effort::Produced, _) => "@best-coding",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Delegation {
    pub profile: String,
    pub effort: Effort,
    /// Menor confianza de las respuestas del modelo de decisión que se usaron.
    pub confidence: Option<f64>,
    /// ¿Lo decidió el modelo de decisión (y no el clasificador determinista)?
    pub by_model: bool,
    /// Confianza entre 0.6 y 0.9: se usa, pero el plan la marca para que el usuario la confirme.
    pub confirm: bool,
}

/// Esfuerzo por palabras clave (es/en): mismo texto, mismo nivel. Es el respaldo sin modelo.
pub fn deterministic_effort(text: &str) -> Effort {
    let t = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&[
        "diseñ",
        "design",
        "arquitect",
        "architect",
        "depur",
        "debug",
        "investig",
        "anali",
        "migra",
        "seguridad",
        "security",
        "concurren",
        "optimiz",
        "refactor",
    ]) {
        Effort::Reasoned
    } else if has(&[
        "typo",
        "renombr",
        "rename",
        "formate",
        "format",
        "readme",
        "comentario",
        "traduc",
        "trivial",
        "version",
        "versión",
    ]) || t.split_whitespace().count() < 5
    {
        Effort::Cheap
    } else {
        Effort::Produced
    }
}

fn deterministic(text: &str) -> (&'static str, Effort) {
    (
        symphony_router::automatic_profile(Some(text)),
        deterministic_effort(text),
    )
}

/// Resultado de una pregunta tras la cascada: lo elegido y su confianza, si se puede usar.
fn usable(request: &Request, i: usize, d: &Decision) -> Option<(usize, f64, bool)> {
    let single = Request {
        state: request.state.clone(),
        questions: vec![request.questions[i].clone()],
    };
    let checked: Result<ValidatedDecisions, DecisionError> =
        ValidatedDecisions::new(&single, vec![d.clone()]);
    let level = cascade(Some(&checked));
    let validated = checked.ok()?;
    let chosen = match d {
        Decision::Choice { index, .. } => *index,
        Decision::Score { level, .. } => *level,
        Decision::Noul { .. } => return None,
    };
    match level {
        Cascade::Act => Some((chosen, validated.confidence(), false)),
        Cascade::Confirm => Some((chosen, validated.confidence(), true)),
        Cascade::Escalate => None,
    }
}

/// Delega una tarea. `decide` es el modelo de decisión (si hay); `forced` el effort pedido.
/// Devuelve también si el modelo falló (para no seguir preguntándole en el resto del plan).
fn delegate_task(
    decide: Option<&(dyn DecisionModel + Send + Sync)>,
    text: &str,
    forced: Option<Effort>,
) -> (Delegation, bool) {
    let (det_kind, det_effort) = deterministic(text);
    let (mut kind, mut effort) = (det_kind, det_effort);
    let (mut confidence, mut by_model, mut confirm, mut failed) =
        (None::<f64>, false, false, false);

    if let Some(model) = decide {
        let request = Request {
            state: text.to_string(),
            questions: vec![
                Question::Choice {
                    prompt: "¿Qué tipo de trabajo es esta tarea?".into(),
                    options: KINDS.iter().map(|(_, t)| (*t).to_string()).collect(),
                },
                Question::Score {
                    prompt: "¿Cuánto razonamiento exige? 0 = mecánica, 1 = implementación normal, 2 = diseño o depuración difícil".into(),
                    levels: 3,
                },
            ],
        };
        match model.decide(&request) {
            Ok(v) => {
                for (i, d) in v.decisions().iter().enumerate() {
                    let Some((chosen, conf, needs_confirm)) = usable(&request, i, d) else {
                        continue;
                    };
                    match d {
                        Decision::Choice { .. } => kind = KINDS[chosen].0,
                        Decision::Score { .. } => effort = Effort::from_level(chosen),
                        Decision::Noul { .. } => continue,
                    }
                    by_model = true;
                    confirm |= needs_confirm;
                    confidence = Some(confidence.map_or(conf, |c: f64| c.min(conf)));
                }
            }
            Err(_) => failed = true,
        }
    }
    if let Some(e) = forced {
        effort = e;
    }
    (
        Delegation {
            profile: profile_for(kind, effort).to_string(),
            effort,
            confidence,
            by_model,
            confirm,
        },
        failed,
    )
}

/// Delega todas las tareas `(id, texto)` de un plan. Si el modelo de decisión falla una vez
/// (caído, lento), el resto del plan va directo al clasificador determinista.
pub fn delegate_plan(
    decide: Option<&(dyn DecisionModel + Send + Sync)>,
    tasks: &[(String, String)],
    forced: Option<Effort>,
) -> HashMap<String, Delegation> {
    let mut model = decide;
    let mut out = HashMap::new();
    for (id, text) in tasks {
        let (delegation, failed) = delegate_task(model, text, forced);
        if failed {
            model = None;
        }
        out.insert(id.clone(), delegation);
    }
    out
}

impl Runtime {
    /// [`delegate_plan`] con el modelo de decisión del daemon, fuera del hilo async (el cliente
    /// HTTP es bloqueante).
    pub async fn delegate_tasks(
        &self,
        tasks: Vec<(String, String)>,
        forced: Option<Effort>,
    ) -> HashMap<String, Delegation> {
        let model = self.decision_model();
        tokio::task::spawn_blocking(move || delegate_plan(model.as_deref(), &tasks, forced))
            .await
            .unwrap_or_default()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Modelo falso: responde siempre lo mismo.
    struct Fake(Result<Vec<Decision>, ()>);
    impl DecisionModel for Fake {
        fn decide(&self, request: &Request) -> Result<ValidatedDecisions, DecisionError> {
            match &self.0 {
                Ok(d) => ValidatedDecisions::new(request, d.clone()),
                Err(()) => Err(DecisionError::Invalid("caído".into())),
            }
        }
    }

    fn answer(kind: usize, kind_p: f64, level: usize, level_p: f64) -> Vec<Decision> {
        let spread = |n: usize, hit: usize, p: f64| -> Vec<f64> {
            (0..n)
                .map(|i| {
                    if i == hit {
                        p
                    } else {
                        (1.0 - p) / (n - 1) as f64
                    }
                })
                .collect()
        };
        vec![
            Decision::Choice {
                index: kind,
                probabilities: spread(4, kind, kind_p),
            },
            Decision::Score {
                level,
                probabilities: spread(3, level, level_p),
            },
        ]
    }

    #[test]
    fn effort_se_parsea_en_es_y_en() {
        assert_eq!(Effort::parse("Barato"), Some(Effort::Cheap));
        assert_eq!(Effort::parse("reasoned"), Some(Effort::Reasoned));
        assert_eq!(Effort::parse("???"), None);
    }

    #[test]
    fn los_extremos_mandan_sobre_el_tipo() {
        assert_eq!(profile_for("@docs", Effort::Cheap), "@cheap");
        assert_eq!(profile_for("@fast", Effort::Reasoned), "@best-reasoning");
        assert_eq!(profile_for("@code", Effort::Produced), "@best-coding");
        assert_eq!(profile_for("@fast", Effort::Produced), "@fastest");
    }

    #[test]
    fn sin_modelo_decide_el_clasificador_determinista() {
        let d = delegate_plan(
            None,
            &[
                (
                    "a".into(),
                    "Depura la fuga de memoria en el scheduler".into(),
                ),
                (
                    "b".into(),
                    "Implementa el endpoint de pedidos con validación".into(),
                ),
            ],
            None,
        );
        assert_eq!(d["a"].profile, "@best-reasoning");
        assert_eq!(d["b"].profile, "@best-coding");
        assert!(!d["a"].by_model && d["a"].confidence.is_none());
    }

    #[test]
    fn confianza_alta_usa_el_modelo_y_media_pide_confirmar() {
        let high = Fake(Ok(answer(3, 0.95, 1, 0.93)));
        let (d, _) = delegate_task(Some(&high), "Redacta la guía", None);
        assert!(d.by_model && !d.confirm);
        assert_eq!(d.profile, "@docs");
        let mid = Fake(Ok(answer(1, 0.7, 1, 0.95)));
        let (d, _) = delegate_task(Some(&mid), "Implementa el endpoint de pedidos", None);
        assert!(d.by_model && d.confirm);
        assert_eq!(d.profile, "@reasoning");
        assert!((d.confidence.unwrap() - 0.7).abs() < 1e-9);
    }

    #[test]
    fn confianza_baja_cae_al_determinista_por_pregunta() {
        // Tipo inseguro (0.4): decide el clasificador; esfuerzo seguro (0.95): decide el modelo.
        let m = Fake(Ok(answer(2, 0.4, 2, 0.95)));
        let (d, _) = delegate_task(
            Some(&m),
            "Implementa el endpoint de pedidos con validación",
            None,
        );
        assert_eq!(d.effort, Effort::Reasoned);
        assert_eq!(d.profile, "@best-reasoning");
        assert!(d.by_model);
    }

    #[test]
    fn el_effort_pedido_manda_y_un_fallo_apaga_el_modelo() {
        let m = Fake(Ok(answer(0, 0.95, 0, 0.95)));
        let (d, _) = delegate_task(
            Some(&m),
            "Implementa el endpoint de pedidos",
            Some(Effort::Reasoned),
        );
        assert_eq!(d.profile, "@best-reasoning");
        let down = Fake(Err(()));
        let tasks = [(
            "a".to_string(),
            "una tarea larga de varias palabras".to_string(),
        )];
        let out = delegate_plan(Some(&down), &tasks, None);
        assert!(!out["a"].by_model, "un modelo caído no puede decidir");
    }
}
