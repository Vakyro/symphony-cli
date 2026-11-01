//! Contrato independiente del backend (ADR-0024).
mod http;
pub use http::HttpDecisionModel;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("contrato de decisión inválido: {0}")]
    Invalid(String),
    #[error("transporte de decisión: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON de decisión: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Question {
    Choice {
        prompt: String,
        options: Vec<String>,
    },
    Score {
        prompt: String,
        levels: usize,
    },
    Noul {
        prompt: String,
    },
}

impl Question {
    pub fn validate(&self) -> Result<(), Error> {
        let valid = match self {
            Self::Choice { options, .. } => (1..=255).contains(&options.len()),
            Self::Score { levels, .. } => (2..=10).contains(levels),
            Self::Noul { .. } => true,
        };
        if valid {
            Ok(())
        } else {
            Err(Error::Invalid("rango de alternativas".into()))
        }
    }
    fn alternatives(&self) -> usize {
        match self {
            Self::Choice { options, .. } => options.len(),
            Self::Score { levels, .. } => *levels,
            Self::Noul { .. } => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub state: String,
    pub questions: Vec<Question>,
}
impl Request {
    pub fn validate(&self) -> Result<(), Error> {
        if self.questions.is_empty() {
            return Err(Error::Invalid("faltan preguntas".into()));
        }
        self.questions.iter().try_for_each(Question::validate)
    }
}

/// Índices de Choice y Score desde cero; Noul ordena [false, true].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Decision {
    Choice {
        index: usize,
        probabilities: Vec<f64>,
    },
    Score {
        level: usize,
        probabilities: Vec<f64>,
    },
    Noul {
        value: bool,
        probabilities: Vec<f64>,
    },
}

/// Solo se construye validando la correspondencia con todas las preguntas.
#[derive(Debug, Clone)]
pub struct ValidatedDecisions(Vec<Decision>);
impl ValidatedDecisions {
    /// La suma admite un error absoluto de 1e-6.
    pub fn new(request: &Request, decisions: Vec<Decision>) -> Result<Self, Error> {
        request.validate()?;
        if request.questions.len() != decisions.len() {
            return Err(Error::Invalid("cantidad de respuestas".into()));
        }
        for (q, d) in request.questions.iter().zip(&decisions) {
            if !matches!(
                (q, d),
                (Question::Choice { .. }, Decision::Choice { .. })
                    | (Question::Score { .. }, Decision::Score { .. })
                    | (Question::Noul { .. }, Decision::Noul { .. })
            ) {
                return Err(Error::Invalid("tipo de respuesta".into()));
            }
            let (index, p) = d.parts();
            if index >= q.alternatives()
                || p.len() != q.alternatives()
                || p.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
                || (p.iter().sum::<f64>() - 1.0).abs() > 1e-6
            {
                return Err(Error::Invalid(
                    "índice o distribución de probabilidades".into(),
                ));
            }
        }
        Ok(Self(decisions))
    }
    pub fn decisions(&self) -> &[Decision] {
        &self.0
    }
    /// Un lote usa la confianza menor para no autorizar decisiones menos seguras.
    pub fn confidence(&self) -> f64 {
        self.0
            .iter()
            .map(|d| {
                let (index, p) = d.parts();
                p[index]
            })
            .fold(1.0, f64::min)
    }
}
impl Decision {
    fn parts(&self) -> (usize, &[f64]) {
        match self {
            Self::Choice {
                index,
                probabilities,
            } => (*index, probabilities),
            Self::Score {
                level,
                probabilities,
            } => (*level, probabilities),
            Self::Noul {
                value,
                probabilities,
            } => (usize::from(*value), probabilities),
        }
    }
}

pub trait DecisionModel {
    fn decide(&self, request: &Request) -> Result<ValidatedDecisions, Error>;
}

impl std::fmt::Debug for dyn DecisionModel + '_ {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DecisionModel")
    }
}

impl std::fmt::Debug for dyn DecisionModel + Send + Sync + '_ {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DecisionModel")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cascade {
    Act,
    Confirm,
    Escalate,
}

/// La ausencia y cualquier error del backend conservan el fallback del llamador.
pub fn cascade(result: Option<&Result<ValidatedDecisions, Error>>) -> Cascade {
    match result {
        Some(Ok(d)) if d.confidence() > 0.9 => Cascade::Act,
        Some(Ok(d)) if d.confidence() >= 0.6 => Cascade::Confirm,
        _ => Cascade::Escalate,
    }
}
