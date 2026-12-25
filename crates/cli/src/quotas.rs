//! Formato CLI de cuotas reales por proveedor (`symphony usage --live` y columna `CUOTA`
//! de `symphony providers`, P22.A4).

use std::fmt::Write as _;

use serde_json::Value;

/// Nombre visible del proveedor para la tabla de `usage --live`.
fn provider_display_name(id: &str) -> &str {
    match id {
        "anthropic" => "Claude",
        "openai" => "Codex",
        "google" => "Antigravity",
        "github" => "Copilot",
        "moonshot" => "Kimi",
        "opencode" => "OpenCode",
        "junie" => "Junie",
        "ollama" => "Ollama",
        other => other,
    }
}

/// Etiqueta corta de grupo para la columna `CUOTA` de `symphony providers`.
fn short_group(group: &str) -> &str {
    let lower = group.trim().to_ascii_lowercase();
    if lower.contains("gemini") {
        "Gemini"
    } else if lower.contains("claude") || lower.contains("gpt") {
        "Claude/GPT"
    } else {
        group.trim()
    }
}

/// Tokens en corto: `950`, `34 k`, `1.2 M`.
fn short_tokens(n: i64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1} M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{:.0} k", n as f64 / 1e3),
        n => n.to_string(),
    }
}

/// Lo usado según Symphony cuando el proveedor no informa su cuota.
fn estimated_use(quota: &Value) -> Option<String> {
    let n = quota["used_tokens_24h"].as_i64()?;
    Some(format!("~{} tokens usados en 24 h", short_tokens(n)))
}

/// Formatea una ventana compacta para la columna `CUOTA`: `5h 89% (reset 2026-12-09 22:29)`.
fn format_window_compact(w: &Value) -> Option<String> {
    let label = w["label"].as_str()?.trim();
    let rem = w["remaining_pct"].as_f64()?;
    let mut out = String::new();
    if let Some(g) = w["group"].as_str().filter(|s| !s.trim().is_empty()) {
        let _ = write!(out, "{} ", short_group(g));
    }
    let _ = write!(out, "{label} {rem:.0}%");
    if let Some(local) = w["resets_at_local"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        let _ = write!(out, " (reset {local})");
    }
    Some(out)
}

/// Contenido de la columna `CUOTA` en `symphony providers`.
///
/// Muestra el `% restante` por ventana y el reinicio en hora local cuando hay datos reales;
/// para Ollama indica `sin cuota (local)`; ante `unknown` conserva `fallback` (salud en base).
pub fn provider_quota_cell(provider: &Value, fallback: &str) -> String {
    if provider["id"].as_str() == Some("ollama") {
        return "sin cuota (local)".to_string();
    }
    let q = &provider["quota"];
    if !q.is_object() {
        return fallback.to_string();
    }
    let source = q["source"].as_str().unwrap_or("unknown");
    let exhausted = q["exhausted"].as_bool().unwrap_or(false);
    if source == "unknown" && !exhausted {
        return match estimated_use(q) {
            // «desconocida» no agrega nada a un uso que ya dice de dónde sale.
            Some(used) if fallback == "desconocida" => format!("{used} (estimado)"),
            Some(used) => format!("{fallback} · {used} (estimado)"),
            None => fallback.to_string(),
        };
    }
    let parts: Vec<String> = q["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(format_window_compact)
        .collect();
    if exhausted {
        let head = match q["exhausted_reason"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            Some(reason) => format!("agotada ({reason})"),
            None => "agotada".to_string(),
        };
        if parts.is_empty() {
            return head;
        }
        return format!("{head} · {}", parts.join(", "));
    }
    if parts.is_empty() {
        return "ilimitada".to_string();
    }
    parts.join(", ")
}

fn source_label(provider: &str, source: &str) -> &'static str {
    if provider == "ollama" {
        return "local";
    }
    match source {
        "live" => "en vivo",
        "cli" => "cli",
        _ => "desconocida",
    }
}

/// Formatea la respuesta IPC de `usage.live` como tabla legible para `symphony usage --live`.
pub fn format_live_usage(v: &Value) -> String {
    let empty = Vec::new();
    let rows = v["quotas"].as_array().unwrap_or(&empty);
    if rows.is_empty() {
        return "Sin proveedores para consultar cuotas en vivo.\n".to_string();
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<12} {:<11} {:<28} {:<16} RESET (LOCAL)",
        "PROVEEDOR", "ORIGEN", "VENTANA", "RESTANTE"
    );

    for q in rows {
        let id = q["provider"].as_str().unwrap_or("?");
        let name = provider_display_name(id);
        let source = q["source"].as_str().unwrap_or("unknown");
        let src = source_label(id, source);
        let exhausted = q["exhausted"].as_bool().unwrap_or(false);
        let reason = q["exhausted_reason"]
            .as_str()
            .filter(|s| !s.trim().is_empty());

        if id == "ollama" {
            let _ = writeln!(
                out,
                "{name:<12} {src:<11} {:<28} {:<16} —",
                "—", "sin cuota"
            );
            continue;
        }

        if let Some(used) = estimated_use(q).filter(|_| !exhausted) {
            let _ = writeln!(
                out,
                "{name:<12} {:<11} {:<28} {used}",
                "estimada", "sin dato"
            );
            continue;
        }

        let windows = q["windows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        if windows.is_empty() {
            let rem = if exhausted {
                match reason {
                    Some(r) => format!("0 % ({r})"),
                    None => "0 % (agotada)".to_string(),
                }
            } else if source == "unknown" {
                "desconocida".to_string()
            } else {
                "ilimitada".to_string()
            };
            let _ = writeln!(out, "{name:<12} {src:<11} {:<28} {rem:<16} —", "—");
            continue;
        }

        for (idx, w) in windows.iter().enumerate() {
            let prov_col = if idx == 0 { name } else { "" };
            let src_col = if idx == 0 { src } else { "" };
            let label = w["label"].as_str().unwrap_or("—");
            let window_col = match w["group"].as_str().filter(|s| !s.trim().is_empty()) {
                Some(g) => format!("{} · {label}", short_group(g)),
                None => label.to_string(),
            };
            let rem_pct = w["remaining_pct"].as_f64().unwrap_or(0.0);
            let rem_col = if exhausted {
                format!("{rem_pct:.0} % (agotada)")
            } else {
                format!("{rem_pct:.0} %")
            };
            let reset_col = w["resets_at_local"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("—");
            let _ = writeln!(
                out,
                "{prov_col:<12} {src_col:<11} {window_col:<28} {rem_col:<16} {reset_col}"
            );
        }
        if let (true, Some(r)) = (exhausted, reason) {
            let _ = writeln!(out, "{:<12} {:<11} motivo: {r}", "", "");
        }
    }

    let _ = writeln!(
        out,
        "Caché de 60 s por proveedor. Con < 10 % restante en una ventana (o agotada) se excluye de la elección automática."
    );
    if rows.iter().any(|q| q["used_tokens_24h"].is_i64()) {
        let _ = writeln!(
            out,
            "«estimada»: el proveedor no informa su cuota; es lo que Symphony contó en todos tus proyectos."
        );
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn provider_quota_cell_formats_windows_exhausted_ollama_and_fallback() {
        let claude = json!({
            "id": "anthropic",
            "quota": {
                "provider": "anthropic",
                "source": "live",
                "exhausted": false,
                "windows": [
                    { "label": "5h", "group": null, "remaining_pct": 89.0, "resets_at_local": "2026-12-09 22:29" },
                    { "label": "7d", "group": null, "remaining_pct": 78.0, "resets_at_local": "2026-12-11 05:59" }
                ]
            }
        });
        assert_eq!(
            provider_quota_cell(&claude, "desconocida"),
            "5h 89% (reset 2026-12-09 22:29), 7d 78% (reset 2026-12-11 05:59)"
        );

        let codex = json!({
            "id": "openai",
            "quota": {
                "provider": "openai",
                "source": "live",
                "exhausted": true,
                "exhausted_reason": "workspace sin créditos",
                "windows": [
                    { "label": "5h", "group": null, "remaining_pct": 100.0, "resets_at_local": "2026-12-09 23:34" }
                ]
            }
        });
        assert_eq!(
            provider_quota_cell(&codex, "desconocida"),
            "agotada (workspace sin créditos) · 5h 100% (reset 2026-12-09 23:34)"
        );

        let agy = json!({
            "id": "google",
            "quota": {
                "provider": "google",
                "source": "cli",
                "exhausted": false,
                "windows": [
                    { "label": "7d", "group": "Gemini Models", "remaining_pct": 100.0, "resets_at_local": "2026-12-16 18:34" },
                    { "label": "5h", "group": "Claude and GPT models", "remaining_pct": 89.0, "resets_at_local": null }
                ]
            }
        });
        assert_eq!(
            provider_quota_cell(&agy, "desconocida"),
            "Gemini 7d 100% (reset 2026-12-16 18:34), Claude/GPT 5h 89%"
        );

        let ollama = json!({
            "id": "ollama",
            "quota": { "provider": "ollama", "source": "unknown", "exhausted": false, "windows": [] }
        });
        assert_eq!(
            provider_quota_cell(&ollama, "desconocida"),
            "sin cuota (local)"
        );

        let unknown = json!({
            "id": "anthropic",
            "quota": { "provider": "anthropic", "source": "unknown", "exhausted": false, "windows": [] }
        });
        assert_eq!(provider_quota_cell(&unknown, "desconocida"), "desconocida");
    }

    #[test]
    fn a_provider_without_quota_shows_what_symphony_counted_and_never_a_percentage() {
        let quota = json!({
            "provider": "moonshot", "source": "unknown", "exhausted": false, "windows": [],
            "used_tokens_24h": 1_240_000
        });
        let table = format_live_usage(&json!({ "quotas": [quota.clone()] }));
        let row = table.lines().find(|l| l.starts_with("Kimi")).unwrap();
        assert!(
            row.contains("estimada") && row.contains("~1.2 M tokens usados en 24 h"),
            "{table}"
        );
        assert!(!row.contains('%'), "{row}");
        let provider = json!({ "id": "moonshot", "quota": quota });
        assert_eq!(
            provider_quota_cell(&provider, "desconocida"),
            "~1.2 M tokens usados en 24 h (estimado)"
        );
        assert_eq!(short_tokens(34_400), "34 k");
        assert_eq!(short_tokens(950), "950");
    }

    #[test]
    fn format_live_usage_renders_all_providers_with_local_reset() {
        let payload = json!({
            "fetched_at": 1_796_880_000,
            "quotas": [
                {
                    "provider": "anthropic",
                    "source": "live",
                    "exhausted": false,
                    "exhausted_reason": null,
                    "windows": [
                        { "label": "5h", "group": null, "remaining_pct": 89.0, "resets_at_local": "2026-12-09 22:29" },
                        { "label": "7d", "group": null, "remaining_pct": 78.0, "resets_at_local": "2026-12-11 05:59" }
                    ]
                },
                {
                    "provider": "openai",
                    "source": "live",
                    "exhausted": true,
                    "exhausted_reason": "workspace sin créditos",
                    "windows": [
                        { "label": "5h", "group": null, "remaining_pct": 100.0, "resets_at_local": "2026-12-09 23:34" }
                    ]
                },
                {
                    "provider": "google",
                    "source": "cli",
                    "exhausted": false,
                    "exhausted_reason": null,
                    "windows": [
                        { "label": "7d", "group": "Gemini Models", "remaining_pct": 100.0, "resets_at_local": "2026-12-16 18:34" },
                        { "label": "5h", "group": "Claude and GPT models", "remaining_pct": 100.0, "resets_at_local": null }
                    ]
                },
                {
                    "provider": "junie",
                    "source": "unknown",
                    "exhausted": false,
                    "exhausted_reason": null,
                    "windows": []
                },
                {
                    "provider": "ollama",
                    "source": "unknown",
                    "exhausted": false,
                    "exhausted_reason": null,
                    "windows": []
                }
            ]
        });
        let table = format_live_usage(&payload);
        assert!(
            table.contains("PROVEEDOR") && table.contains("RESET (LOCAL)"),
            "{table}"
        );
        assert!(
            table.contains("Claude")
                && table.contains("89 %")
                && table.contains("2026-12-09 22:29"),
            "{table}"
        );
        assert!(
            table.contains("Codex")
                && table.contains("agotada")
                && table.contains("workspace sin créditos"),
            "{table}"
        );
        assert!(
            table.contains("Antigravity")
                && table.contains("Gemini · 7d")
                && table.contains("Claude/GPT · 5h"),
            "{table}"
        );
        assert!(
            table.contains("Junie") && table.contains("desconocida"),
            "{table}"
        );
        assert!(
            table.contains("Ollama") && table.contains("sin cuota"),
            "{table}"
        );
    }
}
