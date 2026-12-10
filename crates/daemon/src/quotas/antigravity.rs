//! Cuotas reales de Antigravity (`google`) vía el proceso `agy usage --json`.
//!
//! `agy usage --json` devuelve exit code 2 incluso cuando responde `"status":"SUCCESS"`,
//! así que el exit code se ignora y se valida únicamente la salida JSON + TSV.
//! Mantiene los dos grupos con cuota separada (`Gemini Models` frente a `Claude and GPT models`).

use std::time::Duration;

use serde_json::Value;

use super::{QuotaSnapshot, QuotaSource, QuotaWindow, http, time};

pub const PROVIDER_ID: &str = "google";

/// Etiqueta compacta para las ventanas TSV de `agy usage`.
fn short_window_label(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("five hour") || lower.contains("5h") {
        "5h".to_string()
    } else if lower.contains("weekly") || lower.contains("7d") {
        "7d".to_string()
    } else {
        raw.trim().to_string()
    }
}

/// `true` si el grupo de cuota de Antigravity aplica al modelo `model_id` (`gemini-*` vs `claude-*`/`gpt-*`).
pub fn group_matches_model(group: &str, model_id: &str) -> bool {
    let g = group.to_ascii_lowercase();
    let m = model_id
        .rsplit_once('/')
        .map_or(model_id, |(_, rest)| rest)
        .to_ascii_lowercase();
    if m.contains("gemini") {
        g.contains("gemini")
    } else if m.contains("claude") || m.contains("gpt") {
        g.contains("claude") || g.contains("gpt")
    } else {
        // Familia no reconocida: aplica conservadoramente todas las ventanas.
        true
    }
}

/// Parsea la salida de `agy usage --json` (`{"status":"SUCCESS","response":"<TSV>"}`).
pub fn parse_output(stdout: &str, now_s: i64) -> Option<QuotaSnapshot> {
    let v: Value = parse_json_payload(stdout)?;
    if v.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return None;
    }
    let response = v.get("response").and_then(Value::as_str)?;
    let mut windows = Vec::new();
    for line in response.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 {
            continue;
        }
        let group = cols[0].trim();
        let window_name = cols[1].trim();
        let pct_str = cols[2].trim().trim_end_matches('%').trim();
        let Ok(remaining_pct) = pct_str.parse::<f64>() else {
            continue;
        };
        if !remaining_pct.is_finite() {
            continue;
        }
        let resets_at = cols
            .get(3)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .and_then(time::parse_iso8601_utc);
        let used_pct = (100.0 - remaining_pct).clamp(0.0, 100.0);
        let group_opt = (!group.is_empty()).then(|| group.to_string());
        windows.push(QuotaWindow {
            label: short_window_label(window_name),
            used_pct,
            resets_at,
            group: group_opt,
        });
    }
    if windows.is_empty() {
        return None;
    }
    Some(QuotaSnapshot {
        provider: PROVIDER_ID.to_string(),
        windows,
        fetched_at: now_s,
        source: QuotaSource::Cli,
        exhausted: false,
        exhausted_reason: None,
    })
}

fn parse_json_payload(stdout: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(stdout.trim()) {
        return Some(v);
    }
    // Respaldo si el CLI imprimió un aviso antes/después del objeto JSON.
    let start = stdout.find('{')?;
    let end = stdout.rfind('}')?;
    serde_json::from_str::<Value>(stdout.get(start..=end)?).ok()
}

/// Ejecuta `<agy_program> usage --json` (ignorando exit code 2 si el JSON responde `SUCCESS`).
pub fn fetch_with_bin(agy_program: &str, now_s: i64) -> QuotaSnapshot {
    let Some(out) = http::run_process(
        agy_program,
        &["usage", "--json"],
        None,
        Duration::from_secs(8),
    ) else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    parse_output(&out.stdout, now_s).unwrap_or_else(|| QuotaSnapshot::unknown(PROVIDER_ID, now_s))
}

/// Consulta la cuota real usando `agy` del `PATH`.
pub fn fetch(now_s: i64) -> QuotaSnapshot {
    fetch_with_bin("agy", now_s)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../../fixtures/quotas/antigravity.json");

    #[test]
    fn parses_antigravity_fixture_with_two_groups() {
        let snap = parse_output(FIXTURE, 1_796_880_000).unwrap();
        assert_eq!(snap.provider, "google");
        assert_eq!(snap.source, QuotaSource::Cli);
        assert_eq!(snap.windows.len(), 4);
        assert_eq!(snap.windows[0].group.as_deref(), Some("Gemini Models"));
        assert_eq!(snap.windows[0].label, "7d");
        assert!((snap.windows[0].used_pct - 0.0).abs() < 1e-6);
        assert_eq!(snap.windows[0].resets_at, Some(1_797_474_882));

        assert_eq!(
            snap.windows[2].group.as_deref(),
            Some("Claude and GPT models")
        );
        assert_eq!(snap.windows[2].label, "7d");
        assert!((snap.windows[2].used_pct - 11.0).abs() < 1e-6);
        // La última fila trae reset vacío.
        assert_eq!(snap.windows[3].label, "5h");
        assert_eq!(snap.windows[3].resets_at, None);

        // Grupo separado por modelo:
        assert_eq!(
            snap.min_remaining_pct(Some("google/gemini-4-argon-high")),
            Some(100.0)
        );
        assert_eq!(
            snap.min_remaining_pct(Some("google/claude-opus-4")),
            Some(89.0)
        );
        assert_eq!(
            snap.min_remaining_pct(Some("google/gpt-oss-120b")),
            Some(89.0)
        );
    }

    #[test]
    fn blocks_only_exhausted_group_in_auto_routing() {
        let json = r#"{
            "status": "SUCCESS",
            "response": "Gemini Models\tFive Hour Limit Remaining\t5%\t2026-12-10T07:34:42Z\nClaude and GPT models\tFive Hour Limit Remaining\t95%\t2026-12-10T07:34:42Z\n"
        }"#;
        let snap = parse_output(json, 100).unwrap();
        assert!(snap.is_blocked_for_auto(Some("google/gemini-3-flash")));
        assert!(!snap.is_blocked_for_auto(Some("google/claude-sonnet-4")));
        assert!(!snap.is_blocked_for_auto(Some("google/gpt-oss-120b")));
    }

    #[test]
    fn non_success_status_returns_none() {
        assert!(parse_output(r#"{"status":"ERROR","response":"auth"}"#, 100).is_none());
    }

    #[test]
    fn missing_agy_returns_unknown() {
        let snap = fetch_with_bin("agy-inexistente-p22-a4", 123);
        assert_eq!(snap.source, QuotaSource::Unknown);
        assert!(snap.windows.is_empty());
    }
}
