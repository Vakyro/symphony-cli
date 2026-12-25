//! Cuotas reales de Codex (`openai`) preguntándole al propio CLI: `codex app-server` y el método
//! `account/rateLimits/read` (JSON-RPC, una línea por mensaje, por stdio).
//!
//! Antes (P22.A4) se leía el token de `~/.codex/auth.json`. Ese token vence a los pocos días y
//! solo Codex puede renovarlo, así que la cuota salía «desconocida» en cuanto pasaba un tiempo sin
//! usarlo. El CLI lo renueva solo y Symphony ya no toca su credencial. No gasta cuota.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::{QuotaSnapshot, QuotaSource, QuotaWindow, http};

pub const PROVIDER_ID: &str = "openai";
/// Arranca en ~2 s y responde en ~1 s más; `usage.live` corta a los 15 s.
const TIMEOUT: Duration = Duration::from_secs(12);
const REPLY_ID: i64 = 2;
const REQUESTS: &str = concat!(
    r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"symphony","version":""#,
    env!("CARGO_PKG_VERSION"),
    r#""}}}"#,
    "\n",
    r#"{"method":"initialized"}"#,
    "\n",
    r#"{"id":2,"method":"account/rateLimits/read"}"#,
    "\n",
);

/// Deriva la etiqueta de la ventana desde su duración (nunca por orden).
pub fn window_label(minutes: i64) -> String {
    match minutes {
        m if m <= 0 => "ventana".to_string(),
        m if m % 1_440 == 0 => format!("{}d", m / 1_440),
        m if m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{m}m"),
    }
}

/// Parsea la respuesta de `account/rateLimits/read` a un [`QuotaSnapshot`].
///
/// Agotado es solo lo que Codex declara: `ordinaryUsageAllowed: false`, `spendControlReached` o un
/// `rateLimitReachedType`. Un plan `team` sin créditos extra (`hasCredits: false`) sigue teniendo
/// su cuota normal, así que por sí solo no significa nada.
pub fn parse_response(body: &str, now_s: i64) -> Option<QuotaSnapshot> {
    let v: Value = serde_json::from_str(body).ok()?;
    let result = v.get("result")?;
    let limits = result.get("rateLimits")?.as_object()?;

    let windows: Vec<QuotaWindow> = ["primary", "secondary"]
        .iter()
        .filter_map(|key| {
            let win = limits.get(*key)?;
            let used = win.get("usedPercent")?.as_f64().filter(|x| x.is_finite())?;
            Some(QuotaWindow {
                label: window_label(win["windowDurationMins"].as_i64().unwrap_or(0)),
                used_pct: used.clamp(0.0, 100.0),
                resets_at: win["resetsAt"].as_i64(),
                group: None,
            })
        })
        .collect();

    let reached = limits.get("rateLimitReachedType").and_then(Value::as_str);
    let flag = |v: Option<&Value>| v.and_then(Value::as_bool);
    let exhausted = reached.is_some()
        || flag(result.get("ordinaryUsageAllowed")) == Some(false)
        || flag(limits.get("spendControlReached")) == Some(true);
    if windows.is_empty() && !exhausted {
        return None;
    }
    let exhausted_reason = exhausted.then(|| {
        if reached.is_some_and(|r| r.contains("credits")) {
            "workspace sin créditos".to_string()
        } else {
            "límite de cuota alcanzado".to_string()
        }
    });
    Some(QuotaSnapshot {
        provider: PROVIDER_ID.to_string(),
        windows,
        fetched_at: now_s,
        source: QuotaSource::Cli,
        exhausted,
        exhausted_reason,
    })
}

/// Pregunta la cuota al `codex` indicado.
pub fn fetch_with_bin(codex: &Path, now_s: i64) -> QuotaSnapshot {
    http::ask_json_lines(codex, &["app-server"], REQUESTS, REPLY_ID, TIMEOUT)
        .and_then(|line| parse_response(&line, now_s))
        .unwrap_or_else(|| QuotaSnapshot::unknown(PROVIDER_ID, now_s))
}

/// Pregunta la cuota al `codex` del `PATH`.
pub fn fetch(now_s: i64) -> QuotaSnapshot {
    match symphony_adapter_codex::find_codex() {
        Some(codex) => fetch_with_bin(&codex, now_s),
        None => QuotaSnapshot::unknown(PROVIDER_ID, now_s),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../../fixtures/quotas/codex.json");

    #[test]
    fn a_team_plan_without_extra_credits_still_has_its_normal_quota() {
        let snap = parse_response(FIXTURE, 100).unwrap();
        assert_eq!(snap.source, QuotaSource::Cli);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].label, "5h");
        assert_eq!(snap.windows[0].resets_at, Some(1_798_181_326));
        assert_eq!(snap.windows[1].label, "7d");
        assert!(!snap.exhausted);
        assert_eq!(snap.min_remaining_pct(None), Some(97.0));
        assert!(!snap.is_blocked_for_auto(None));
    }

    #[test]
    fn exhausted_only_when_codex_says_so() {
        let with = |key: &str, value: Value| {
            let mut v: Value = serde_json::from_str(FIXTURE).unwrap();
            if key == "ordinaryUsageAllowed" {
                v["result"][key] = value;
            } else {
                v["result"]["rateLimits"][key] = value;
            }
            parse_response(&v.to_string(), 100).unwrap()
        };
        let limit = with("rateLimitReachedType", "rate_limit_reached".into());
        assert!(limit.is_blocked_for_auto(None));
        assert_eq!(
            limit.exhausted_reason.as_deref(),
            Some("límite de cuota alcanzado")
        );
        let credits = with(
            "rateLimitReachedType",
            "workspace_owner_credits_depleted".into(),
        );
        assert_eq!(
            credits.exhausted_reason.as_deref(),
            Some("workspace sin créditos")
        );
        assert!(with("ordinaryUsageAllowed", false.into()).exhausted);
        assert!(with("spendControlReached", true.into()).exhausted);
    }

    #[test]
    fn an_error_reply_or_an_unknown_shape_is_not_a_quota() {
        for body in [
            r#"{"id":2,"error":{"code":-32600,"message":"not logged in"}}"#,
            r#"{"id":2,"result":{}}"#,
            r#"{"id":2,"result":{"rateLimits":{"primary":null}}}"#,
            "no es json",
        ] {
            assert_eq!(parse_response(body, 1), None, "{body}");
        }
    }

    #[test]
    fn a_missing_codex_is_unknown() {
        let snap = fetch_with_bin(Path::new("symphony-codex-inexistente"), 123);
        assert_eq!(snap.source, QuotaSource::Unknown);
    }
}
