//! Cuotas reales de Copilot (`github`) vía `GET https://api.github.com/copilot_internal/user`.
//!
//! El token se obtiene al vuelo ejecutando `gh auth token` como proceso (nunca leyendo archivos
//! de configuración de `gh`) y se envía por stdin a `curl` con `Authorization: token <tok>`.

use std::time::Duration;

use serde_json::Value;

use super::{QuotaSnapshot, QuotaSource, QuotaWindow, http, time};

pub const PROVIDER_ID: &str = "github";
const ENDPOINT: &str = "https://api.github.com/copilot_internal/user";

/// Parsea la respuesta JSON de `/copilot_internal/user` a un [`QuotaSnapshot`].
///
/// Genera una ventana por cada entrada en `quota_snapshots` con `unlimited: false`,
/// con `used_pct = 100 - percent_remaining` y `resets_at = quota_reset_date`.
pub fn parse_response(body: &str, now_s: i64) -> Option<QuotaSnapshot> {
    let v: Value = serde_json::from_str(body).ok()?;
    let obj = v.as_object()?;
    let snapshots = obj.get("quota_snapshots").and_then(Value::as_object)?;

    let resets_at = obj
        .get("quota_reset_date_utc")
        .or_else(|| obj.get("quota_reset_date"))
        .and_then(Value::as_str)
        .and_then(time::parse_iso8601_utc);

    let mut keys: Vec<&String> = snapshots.keys().collect();
    keys.sort();

    let mut windows = Vec::new();
    for key in keys {
        let Some(entry) = snapshots.get(key).and_then(Value::as_object) else {
            continue;
        };
        if entry
            .get("unlimited")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            continue;
        }
        let Some(remaining) = entry
            .get("percent_remaining")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite())
        else {
            continue;
        };
        let used_pct = (100.0 - remaining).clamp(0.0, 100.0);
        let label = match key.as_str() {
            "premium_interactions" => "premium".to_string(),
            other => other.replace('_', " "),
        };
        windows.push(QuotaWindow {
            label,
            used_pct,
            resets_at,
            group: None,
        });
    }

    Some(QuotaSnapshot {
        provider: PROVIDER_ID.to_string(),
        windows,
        fetched_at: now_s,
        source: QuotaSource::Live,
        exhausted: false,
        exhausted_reason: None,
    })
}

/// Obtiene el token vía `<gh_program> auth token` y consulta la cuota real.
pub fn fetch_with_gh(gh_program: &str, now_s: i64) -> QuotaSnapshot {
    let Some(out) = http::run_process(gh_program, &["auth", "token"], None, Duration::from_secs(5))
    else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    if out.exit_code != Some(0) {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    }
    let token = out.stdout.trim();
    if token.is_empty() {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    }
    let auth = format!("token {token}");
    let Some(body) = http::get_json(ENDPOINT, &[("Authorization", &auth)]) else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    parse_response(&body, now_s).unwrap_or_else(|| QuotaSnapshot::unknown(PROVIDER_ID, now_s))
}

/// Consulta la cuota real usando `gh` del `PATH`.
pub fn fetch(now_s: i64) -> QuotaSnapshot {
    fetch_with_gh("gh", now_s)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../../fixtures/quotas/copilot.json");

    #[test]
    fn parses_copilot_fixture_and_skips_unlimited() {
        let snap = parse_response(FIXTURE, 1_796_880_000).unwrap();
        assert_eq!(snap.provider, "github");
        assert_eq!(snap.source, QuotaSource::Live);
        assert_eq!(snap.windows.len(), 1);
        assert_eq!(snap.windows[0].label, "premium");
        assert!((snap.windows[0].used_pct - 0.0).abs() < 1e-6);
        assert_eq!(snap.windows[0].resets_at, Some(1_798_761_600));
        assert_eq!(snap.min_remaining_pct(None), Some(100.0));
    }

    #[test]
    fn converts_percent_remaining_to_used_pct() {
        let json = r#"{
            "quota_reset_date": "2027-01-01",
            "quota_snapshots": {
                "chat": { "unlimited": true, "percent_remaining": 100.0 },
                "premium_interactions": { "unlimited": false, "percent_remaining": 7.5 }
            }
        }"#;
        let snap = parse_response(json, 100).unwrap();
        assert_eq!(snap.windows.len(), 1);
        assert!((snap.windows[0].used_pct - 92.5).abs() < 1e-6);
        assert_eq!(snap.min_remaining_pct(None), Some(7.5));
        assert!(snap.is_blocked_for_auto(None));
    }

    #[test]
    fn missing_gh_returns_unknown_without_network() {
        let snap = fetch_with_gh("gh-inexistente-p22-a4", 123);
        assert_eq!(snap.source, QuotaSource::Unknown);
        assert!(snap.windows.is_empty());
    }
}
