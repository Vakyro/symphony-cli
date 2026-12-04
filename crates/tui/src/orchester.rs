//! `/orchester` en el chat (P19.S5): del mensaje al plan que el usuario aprueba. Lógica pura:
//! el estado del flujo y el texto del plan con el profile y el esfuerzo de cada tarea.

use serde_json::Value;

/// Dónde va un `/orchester` del chat.
#[derive(Debug, Clone, PartialEq)]
pub enum Flow {
    /// El planeador está escribiendo el plan.
    Planning { agent: String },
    /// El plan está listo: Enter lo lanza, Esc lo descarta.
    Review { agent: String, status: Value },
}

impl Flow {
    pub fn agent(&self) -> &str {
        match self {
            Self::Planning { agent } | Self::Review { agent, .. } => agent,
        }
    }
}

/// Texto del plan: una fila por tarea con su profile, esfuerzo y confianza.
pub fn render_plan(status: &Value) -> String {
    let mut out = String::new();
    let plan = &status["plan"];
    out.push_str(&format!(
        "Plan: {}\n",
        plan["title"].as_str().unwrap_or("(sin título)")
    ));
    let rows = status["delegations"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let by_id = |id: &str| rows.iter().find(|r| r["id"].as_str() == Some(id)).cloned();
    for (pi, phase) in plan["phases"].as_array().into_iter().flatten().enumerate() {
        out.push_str(&format!(
            "\nFase {}: {}\n",
            pi + 1,
            phase["title"].as_str().unwrap_or("")
        ));
        if let Some(v) = phase["verify"].as_str() {
            out.push_str(&format!("  verifica: {v}\n"));
        }
        for (ti, t) in phase["tasks"].as_array().into_iter().flatten().enumerate() {
            let id = t["id"]
                .as_str()
                .map_or_else(|| format!("f{}t{}", pi + 1, ti + 1), str::to_string);
            let needs = t["needs"]
                .as_array()
                .filter(|n| !n.is_empty())
                .map(|n| {
                    let ids: Vec<&str> = n.iter().filter_map(Value::as_str).collect();
                    format!(" (espera a {})", ids.join(", "))
                })
                .unwrap_or_default();
            let who = by_id(&id).map_or_else(String::new, |d| {
                let conf = d["confidence"]
                    .as_f64()
                    .map(|c| format!(" {:.0} %", c * 100.0))
                    .unwrap_or_default();
                let src = if d["by_model"].as_bool() == Some(true) {
                    "modelo de decisión"
                } else {
                    "reglas"
                };
                let ask = if d["confirm"].as_bool() == Some(true) {
                    ", a confirmar"
                } else {
                    ""
                };
                format!(
                    "  → {} · {}  [{src}{conf}{ask}]",
                    d["profile"].as_str().unwrap_or("?"),
                    d["effort"].as_str().unwrap_or("?")
                )
            });
            out.push_str(&format!(
                "  [{id}] {}{needs}{who}\n",
                t["text"].as_str().unwrap_or("")
            ));
        }
    }
    out
}

/// Qué escribió el usuario tras `/orchester`: `None` si el mensaje no es ese comando;
/// `Some("")` si falta el qué orquestar.
pub fn parse_command(input: &str) -> Option<&str> {
    let t = input.trim();
    let rest = t.strip_prefix("/orchester")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn la_tabla_muestra_profile_esfuerzo_y_dependencias() {
        let status = json!({
            "plan": {"title": "orquestado", "phases": [{
                "title": "base", "verify": "cargo test",
                "tasks": [
                    {"id": "A1", "text": "Depura el scheduler", "needs": []},
                    {"id": "A2", "text": "Documenta", "needs": ["A1"]}
                ]
            }]},
            "delegations": [
                {"id": "A1", "profile": "@best-reasoning", "effort": "razonado",
                 "confidence": 0.93, "by_model": true, "confirm": false},
                {"id": "A2", "profile": "@cheap", "effort": "barato",
                 "confidence": 0.7, "by_model": true, "confirm": true}
            ]
        });
        let out = render_plan(&status);
        assert!(out.contains("Fase 1: base") && out.contains("verifica: cargo test"));
        assert!(out.contains(
            "[A1] Depura el scheduler  → @best-reasoning · razonado  [modelo de decisión 93 %]"
        ));
        assert!(out.contains("(espera a A1)") && out.contains("a confirmar"));
    }

    #[test]
    fn sin_delegacion_la_tabla_solo_lista_el_plan() {
        let out = render_plan(&json!({"plan": {"title": "t", "phases": [{
            "title": "p", "tasks": [{"id": null, "text": "algo", "needs": []}]}]}}));
        assert!(out.contains("[f1t1] algo") && !out.contains('→'));
    }

    #[test]
    fn el_comando_se_reconoce_solo_completo() {
        assert_eq!(
            parse_command("/orchester arregla el router"),
            Some("arregla el router")
        );
        assert_eq!(parse_command("  /orchester  "), Some(""));
        assert_eq!(parse_command("/orchesterx"), None);
        assert_eq!(parse_command("hola /orchester"), None);
    }
}
