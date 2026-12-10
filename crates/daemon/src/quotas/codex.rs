//! Cuotas reales de Codex (`openai`) vía `GET https://chatgpt.com/backend-api/wham/usage`.
//!
//! Lee `tokens.access_token` y `tokens.account_id` al vuelo desde `~/.codex/auth.json`.
//! El nombre de cada ventana sale de `limit_window_seconds`, no del orden de los campos.
//! Si `limit_reached` es `true`, `allowed` es `false`, o `credits.has_credits` es `false`
//! en un plan de workspace (`team`, `workspace`, `business`, `enterprise`), el proveedor
//! queda marcado como agotado.

use std::path::Path;

use serde_json::Value;

use super::{QuotaSnapshot, QuotaSource, QuotaWindow, http};

pub const PROVIDER_ID: &str = "openai";
const ENDPOINT: &str = "https://chatgpt.com/backend-api/wham/usage";

/// Extrae `(access_token, account_id)` del contenido de `~/.codex/auth.json`.
pub fn extract_credentials(auth_json: &str) -> Option<(String, Option<String>)> {
    let v: Value = serde_json::from_str(auth_json).ok()?;
    let tokens = v.get("tokens")?;
    let access_token = tokens.get("access_token")?.as_str()?.trim();
    if access_token.is_empty() {
        return None;
    }
    let account_id = tokens
        .get("account_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((access_token.to_string(), account_id))
}

/// Deriva la etiqueta de la ventana desde `limit_window_seconds` (nunca por orden).
pub fn window_label(limit_window_seconds: i64) -> String {
    if limit_window_seconds <= 0 {
        return "ventana".to_string();
    }
    if limit_window_seconds % 86_400 == 0 {
        format!("{}d", limit_window_seconds / 86_400)
    } else if limit_window_seconds % 3_600 == 0 {
        format!("{}h", limit_window_seconds / 3_600)
    } else if limit_window_seconds >= 60 {
        format!("{}m", limit_window_seconds / 60)
    } else {
        format!("{limit_window_seconds}s")
    }
}

/// ¿El plan corresponde a un workspace compartido que depende de créditos del workspace?
pub fn is_workspace_plan(plan_type: Option<&str>) -> bool {
    let Some(plan) = plan_type else {
        return false;
    };
    matches!(
        plan.trim().to_ascii_lowercase().as_str(),
        "team" | "workspace" | "business" | "enterprise"
    )
}

/// Parsea la respuesta JSON de `/backend-api/wham/usage` a un [`QuotaSnapshot`].
pub fn parse_response(body: &str, now_s: i64) -> Option<QuotaSnapshot> {
    let v: Value = serde_json::from_str(body).ok()?;
    let obj = v.as_object()?;
    let rate_limit = obj.get("rate_limit").and_then(Value::as_object)?;

    let mut windows = Vec::new();
    for key in ["primary_window", "secondary_window"] {
        let Some(win) = rate_limit.get(key).and_then(Value::as_object) else {
            continue;
        };
        let Some(used) = win
            .get("used_percent")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite())
        else {
            continue;
        };
        let secs = win
            .get("limit_window_seconds")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let resets_at = win.get("reset_at").and_then(Value::as_i64);
        windows.push(QuotaWindow {
            label: window_label(secs),
            used_pct: used.clamp(0.0, 100.0),
            resets_at,
            group: None,
        });
    }

    let limit_reached = rate_limit
        .get("limit_reached")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let not_allowed = rate_limit
        .get("allowed")
        .and_then(Value::as_bool)
        .is_some_and(|allowed| !allowed);
    let plan_type = obj.get("plan_type").and_then(Value::as_str);
    let has_credits = obj
        .get("credits")
        .and_then(|c| c.get("has_credits"))
        .and_then(Value::as_bool);
    let workspace_no_credits = is_workspace_plan(plan_type) && has_credits == Some(false);

    let (exhausted, exhausted_reason) = if limit_reached || not_allowed {
        (true, Some("límite de cuota alcanzado".to_string()))
    } else if workspace_no_credits {
        (true, Some("workspace sin créditos".to_string()))
    } else {
        (false, None)
    };

    if windows.is_empty() && !exhausted {
        return None;
    }

    Some(QuotaSnapshot {
        provider: PROVIDER_ID.to_string(),
        windows,
        fetched_at: now_s,
        source: QuotaSource::Live,
        exhausted,
        exhausted_reason,
    })
}

/// Consulta la cuota real leyendo `~/.codex/auth.json` bajo `home`.
pub fn fetch_from_home(home: Option<&Path>, now_s: i64) -> QuotaSnapshot {
    let Some(home) = home else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    let auth_path = home.join(".codex").join("auth.json");
    let Ok(raw) = std::fs::read_to_string(&auth_path) else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    let Some((access_token, account_id)) = extract_credentials(&raw) else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    let auth = format!("Bearer {access_token}");
    let mut headers: Vec<(&str, &str)> = vec![("Authorization", &auth)];
    if let Some(id) = account_id.as_deref() {
        headers.push(("chatgpt-account-id", id));
    }
    let Some(body) = http::get_json(ENDPOINT, &headers) else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    parse_response(&body, now_s).unwrap_or_else(|| QuotaSnapshot::unknown(PROVIDER_ID, now_s))
}

/// Consulta la cuota real usando el directorio personal del sistema.
pub fn fetch(now_s: i64) -> QuotaSnapshot {
    fetch_from_home(std::env::home_dir().as_deref(), now_s)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../../fixtures/quotas/codex.json");

    #[test]
    fn parses_codex_fixture_and_marks_workspace_without_credits_exhausted() {
        let snap = parse_response(FIXTURE, 1_796_880_000).unwrap();
        assert_eq!(snap.provider, "openai");
        assert_eq!(snap.source, QuotaSource::Live);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].label, "5h");
        assert!((snap.windows[0].used_pct - 0.0).abs() < 1e-6);
        assert_eq!(snap.windows[0].resets_at, Some(1_796_888_061));
        assert_eq!(snap.windows[1].label, "7d");
        assert!((snap.windows[1].used_pct - 8.0).abs() < 1e-6);
        // `plan_type: "team"` con `credits.has_credits: false` → agotado.
        assert!(snap.exhausted);
        assert_eq!(snap.min_remaining_pct(None), Some(0.0));
        assert!(snap.is_blocked_for_auto(None));
    }

    #[test]
    fn derives_labels_from_seconds_not_field_order_and_respects_personal_plan() {
        let json = r#"{
            "plan_type": "plus",
            "rate_limit": {
                "allowed": true,
                "limit_reached": false,
                "primary_window": { "used_percent": 15, "limit_window_seconds": 604800, "reset_at": 1797029660 },
                "secondary_window": { "used_percent": 40, "limit_window_seconds": 18000, "reset_at": 1796888061 }
            },
            "credits": { "has_credits": false }
        }"#;
        let snap = parse_response(json, 100).unwrap();
        assert_eq!(snap.windows[0].label, "7d");
        assert_eq!(snap.windows[1].label, "5h");
        assert!(!snap.exhausted);
        assert_eq!(snap.min_remaining_pct(None), Some(60.0));
        assert!(!snap.is_blocked_for_auto(None));
    }

    #[test]
    fn limit_reached_overrides_used_percent() {
        let json = r#"{
            "plan_type": "plus",
            "rate_limit": {
                "allowed": true,
                "limit_reached": true,
                "primary_window": { "used_percent": 12, "limit_window_seconds": 18000, "reset_at": 1796888061 }
            },
            "credits": { "has_credits": true }
        }"#;
        let snap = parse_response(json, 100).unwrap();
        assert!(snap.exhausted);
        assert_eq!(snap.min_remaining_pct(None), Some(0.0));
        assert!(snap.is_blocked_for_auto(None));
    }

    #[test]
    fn extracts_codex_credentials() {
        let json = r#"{"tokens":{"access_token":"tok-1","account_id":"acc-1"}}"#;
        assert_eq!(
            extract_credentials(json),
            Some(("tok-1".to_string(), Some("acc-1".to_string())))
        );
        assert_eq!(extract_credentials(r#"{"tokens":{}}"#), None);
    }

    #[test]
    fn missing_credentials_returns_unknown_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let snap = fetch_from_home(Some(dir.path()), 123);
        assert_eq!(snap.source, QuotaSource::Unknown);
        assert!(snap.windows.is_empty());
    }
}
