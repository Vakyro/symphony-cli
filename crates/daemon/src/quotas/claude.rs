//! Cuotas reales de Claude (`anthropic`) vía `GET https://api.anthropic.com/api/oauth/usage`.
//!
//! Lee `claudeAiOauth.accessToken` al vuelo desde `~/.claude/.credentials.json` sin guardarlo
//! ni registrarlo en logs. Ante archivo ausente, 401 o JSON inesperado devuelve `Unknown`.

use std::path::Path;

use serde_json::Value;

use super::{QuotaSnapshot, QuotaSource, QuotaWindow, http, time};

pub const PROVIDER_ID: &str = "anthropic";
const ENDPOINT: &str = "https://api.anthropic.com/api/oauth/usage";
const BETA_HEADER: &str = "oauth-2025-04-20";

/// Extrae `claudeAiOauth.accessToken` del contenido de `~/.claude/.credentials.json`.
pub fn extract_token(credentials_json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(credentials_json).ok()?;
    let token = v.get("claudeAiOauth")?.get("accessToken")?.as_str()?.trim();
    (!token.is_empty()).then(|| token.to_string())
}

/// Parsea la respuesta JSON de `/api/oauth/usage` a un [`QuotaSnapshot`].
///
/// Ventanas: `five_hour` (`5h`), `seven_day` (`7d`), más `seven_day_opus` (`7d opus`) y
/// `seven_day_sonnet` (`7d sonnet`) solo cuando no son `null`. El resto de claves en clave
/// (`tangelo`, `amber_ladder`, …) se ignoran.
pub fn parse_response(body: &str, now_s: i64) -> Option<QuotaSnapshot> {
    let v: Value = serde_json::from_str(body).ok()?;
    let obj = v.as_object()?;
    let keys = [
        ("five_hour", "5h"),
        ("seven_day", "7d"),
        ("seven_day_opus", "7d opus"),
        ("seven_day_sonnet", "7d sonnet"),
    ];
    let mut windows = Vec::new();
    for (key, label) in keys {
        let Some(entry) = obj.get(key).and_then(Value::as_object) else {
            continue;
        };
        let Some(util) = entry
            .get("utilization")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite())
        else {
            continue;
        };
        let resets_at = entry
            .get("resets_at")
            .and_then(Value::as_str)
            .and_then(time::parse_iso8601_utc);
        windows.push(QuotaWindow {
            label: label.to_string(),
            used_pct: util.clamp(0.0, 100.0),
            resets_at,
            group: None,
        });
    }
    if windows.is_empty() {
        return None;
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

/// Consulta la cuota real leyendo `~/.claude/.credentials.json` bajo `home`.
pub fn fetch_from_home(home: Option<&Path>, now_s: i64) -> QuotaSnapshot {
    let Some(home) = home else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    let creds_path = home.join(".claude").join(".credentials.json");
    let Ok(raw) = std::fs::read_to_string(&creds_path) else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    let Some(token) = extract_token(&raw) else {
        return QuotaSnapshot::unknown(PROVIDER_ID, now_s);
    };
    let auth = format!("Bearer {token}");
    let Some(body) = http::get_json(
        ENDPOINT,
        &[("Authorization", &auth), ("anthropic-beta", BETA_HEADER)],
    ) else {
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

    const FIXTURE: &str = include_str!("../../../../fixtures/quotas/claude.json");

    #[test]
    fn parses_claude_fixture() {
        let snap = parse_response(FIXTURE, 1_796_880_000).unwrap();
        assert_eq!(snap.provider, "anthropic");
        assert_eq!(snap.source, QuotaSource::Live);
        assert!(!snap.exhausted);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].label, "5h");
        assert!((snap.windows[0].used_pct - 11.0).abs() < 1e-6);
        assert_eq!(snap.windows[0].resets_at, Some(1_796_884_199));
        assert_eq!(snap.windows[1].label, "7d");
        assert!((snap.windows[1].used_pct - 22.0).abs() < 1e-6);
        assert_eq!(snap.min_remaining_pct(None), Some(78.0));
    }

    #[test]
    fn includes_opus_and_sonnet_windows_only_when_non_null() {
        let json = r#"{
            "five_hour": { "utilization": 5.0, "resets_at": "2026-12-10T06:29:59Z" },
            "seven_day": { "utilization": 15.0, "resets_at": null },
            "seven_day_opus": { "utilization": 92.0, "resets_at": "2026-12-11T00:00:00Z" },
            "seven_day_sonnet": null
        }"#;
        let snap = parse_response(json, 100).unwrap();
        let labels: Vec<&str> = snap.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, vec!["5h", "7d", "7d opus"]);
        assert_eq!(snap.min_remaining_pct(None), Some(8.0));
        assert!(snap.is_blocked_for_auto(None));
    }

    #[test]
    fn extracts_oauth_token_and_rejects_empty() {
        assert_eq!(
            extract_token(r#"{"claudeAiOauth":{"accessToken":"tok-abc"}}"#).as_deref(),
            Some("tok-abc")
        );
        assert_eq!(
            extract_token(r#"{"claudeAiOauth":{"accessToken":"   "}}"#),
            None
        );
        assert_eq!(extract_token("{}"), None);
    }

    #[test]
    fn missing_credentials_returns_unknown_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let snap = fetch_from_home(Some(dir.path()), 123);
        assert_eq!(snap.source, QuotaSource::Unknown);
        assert!(snap.windows.is_empty());
    }
}
