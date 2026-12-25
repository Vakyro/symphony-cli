//! Cuotas reales por proveedor (P22.A4, especificación en `docs/quotas/README.md`).
//!
//! Cada proveedor tiene su parser puro (probado con `fixtures/quotas/`) separado de la E/S.
//! Reglas invariantes:
//! - Fallo silencioso → `QuotaSource::Unknown`; nunca tumba el daemon ni el router.
//! - Los tokens se leen al vuelo, nunca se persisten ni se loguean (`symphony_core::redact`).
//! - Caché de 60 s por proveedor (`QuotaCache`).
//! - Junie, OpenCode y Ollama devuelven `Unknown`/sin cuota; Ollama nunca se excluye por cuota.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod copilot;
pub mod http;
pub mod time;

use std::collections::HashMap;
use std::sync::Mutex;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Vigencia por defecto del caché de cuotas en segundos.
pub const CACHE_TTL_SECS: i64 = 60;
/// Umbral por debajo del cual el router excluye al proveedor de la elección automática.
pub const AUTO_ROUTING_MIN_REMAINING_PCT: f64 = 10.0;

/// Proveedores conocidos en el orden de reporte de `symphony usage --live`.
pub const KNOWN_PROVIDERS: [&str; 8] = [
    "anthropic",
    "openai",
    "google",
    "github",
    "moonshot",
    "opencode",
    "junie",
    "ollama",
];

/// Origen del dato de cuota.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaSource {
    /// Respuesta directa del endpoint HTTPS del proveedor.
    Live,
    /// Salida estructurada de un subcomando del CLI (`agy usage --json`).
    Cli,
    /// Sin endpoint, sin credenciales o fallo silencioso.
    Unknown,
}

/// Una ventana de cuota de un proveedor (`5h`, `7d`, `premium`, …).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub label: String,
    /// Porcentaje usado (`0.0..=100.0`).
    pub used_pct: f64,
    /// Instante de reinicio en segundos Unix UTC, si se conoce.
    pub resets_at: Option<i64>,
    /// Grupo de modelos (Antigravity separa `Gemini Models` de `Claude and GPT models`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl QuotaWindow {
    /// Porcentaje restante (`0.0..=100.0`).
    pub fn remaining_pct(&self) -> f64 {
        if !self.used_pct.is_finite() {
            return 0.0;
        }
        (100.0 - self.used_pct).clamp(0.0, 100.0)
    }
}

/// Fotografía de cuota de un proveedor en un instante dado.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub provider: String,
    pub windows: Vec<QuotaWindow>,
    /// Epoch en segundos UTC en que se consultó.
    pub fetched_at: i64,
    pub source: QuotaSource,
    /// `true` si el proveedor reportó `limit_reached`, `allowed == false` o workspace sin créditos.
    #[serde(default)]
    pub exhausted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exhausted_reason: Option<String>,
}

impl QuotaSnapshot {
    /// Resultado neutro ante ausencia de credenciales, endpoint inexistente o error.
    pub fn unknown(provider: impl Into<String>, now_s: i64) -> Self {
        Self {
            provider: provider.into(),
            windows: Vec::new(),
            fetched_at: now_s,
            source: QuotaSource::Unknown,
            exhausted: false,
            exhausted_reason: None,
        }
    }

    /// Ventanas aplicables al modelo indicado (en Antigravity filtra por grupo de modelos).
    pub fn relevant_windows(&self, model_id: Option<&str>) -> Vec<&QuotaWindow> {
        if self.provider == antigravity::PROVIDER_ID
            && let Some(model) = model_id
        {
            let matched: Vec<&QuotaWindow> = self
                .windows
                .iter()
                .filter(|w| {
                    w.group
                        .as_deref()
                        .is_none_or(|g| antigravity::group_matches_model(g, model))
                })
                .collect();
            if !matched.is_empty() {
                return matched;
            }
        }
        self.windows.iter().collect()
    }

    /// Cuota restante más apretada (`min(100 - used_pct)`) para el router.
    /// Devuelve `None` para Ollama (local, sin cuota) o cuando no hay ventanas ni agotamiento.
    pub fn min_remaining_pct(&self, model_id: Option<&str>) -> Option<f64> {
        if self.provider == "ollama" {
            return None;
        }
        if self.exhausted {
            return Some(0.0);
        }
        self.relevant_windows(model_id)
            .into_iter()
            .map(QuotaWindow::remaining_pct)
            .min_by(f64::total_cmp)
    }

    /// Instante de reinicio (epoch s) de la ventana más apretada, si existe.
    pub fn tightest_reset_at(&self, model_id: Option<&str>) -> Option<i64> {
        self.relevant_windows(model_id)
            .into_iter()
            .min_by(|a, b| a.remaining_pct().total_cmp(&b.remaining_pct()))
            .and_then(|w| w.resets_at)
    }

    /// `true` si el router debe excluir este proveedor/modelo de la elección automática:
    /// menos de 10 % restante en alguna ventana aplicable o `exhausted` (`limit_reached`/sin créditos).
    /// Ollama nunca se excluye por cuota; `Unknown` tampoco.
    pub fn is_blocked_for_auto(&self, model_id: Option<&str>) -> bool {
        if self.provider == "ollama" {
            return false;
        }
        if self.exhausted {
            return true;
        }
        self.min_remaining_pct(model_id)
            .is_some_and(|rem| rem < AUTO_ROUTING_MIN_REMAINING_PCT)
    }

    /// Serializa el snapshot para IPC incluyendo `% restante` y reset en hora local.
    pub fn to_ipc_json(&self, conn: Option<&Connection>) -> Value {
        let windows: Vec<Value> = self
            .windows
            .iter()
            .map(|w| {
                json!({
                    "label": w.label,
                    "group": w.group,
                    "used_pct": w.used_pct,
                    "remaining_pct": w.remaining_pct(),
                    "resets_at": w.resets_at,
                    "resets_at_local": w.resets_at.map(|ts| time::format_local(conn, ts)),
                })
            })
            .collect();
        json!({
            "provider": self.provider,
            "source": self.source,
            "fetched_at": self.fetched_at,
            "exhausted": self.exhausted,
            "exhausted_reason": self.exhausted_reason,
            "min_remaining_pct": self.min_remaining_pct(None),
            "windows": windows,
        })
    }
}

/// Respuesta IPC de `usage.live` con `% restante` y reinicios en hora local.
pub fn list_to_ipc_json(
    snapshots: &[QuotaSnapshot],
    conn: Option<&Connection>,
    now_s: i64,
) -> Value {
    json!({
        "fetched_at": now_s,
        "quotas": snapshots
            .iter()
            .map(|s| s.to_ipc_json(conn))
            .collect::<Vec<_>>(),
    })
}

/// Adjunta el bloque `quota` (con ventanas en `% restante` y reset local) a cada fila
/// devuelta por `providers::list`.
pub fn attach_to_providers(
    providers: &mut Value,
    snapshots: &HashMap<String, QuotaSnapshot>,
    conn: Option<&Connection>,
    now_s: i64,
) {
    let Some(rows) = providers.as_array_mut() else {
        return;
    };
    for row in rows {
        let Some(id) = row.get("id").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        let quota = match snapshots.get(&id) {
            Some(snap) => snap.to_ipc_json(conn),
            None => QuotaSnapshot::unknown(&id, now_s).to_ipc_json(conn),
        };
        row["quota"] = quota;
    }
}

/// Uso contado por Symphony para un proveedor que no informa su cuota. Son tokens, no un
/// porcentaje: sin conocer el tope, un porcentaje sería inventado.
pub fn attach_estimate(quota: &mut Value, used_24h: &HashMap<String, i64>) {
    if quota["source"] != "unknown" || quota["provider"] == "ollama" {
        return;
    }
    let used = quota["provider"].as_str().and_then(|p| used_24h.get(p));
    if let Some(n) = used.copied().filter(|n| *n > 0) {
        quota["used_tokens_24h"] = json!(n);
    }
}

/// Epoch actual en segundos UTC.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Consulta en vivo (sin caché) la cuota de un proveedor.
///
/// - `anthropic` → endpoint OAuth de Claude (`~/.claude/.credentials.json`)
/// - `openai` → `codex app-server` (`account/rateLimits/read`)
/// - `github` → endpoint interno de Copilot (`gh auth token`)
/// - `google` → `agy usage --json`
/// - `junie`, `opencode`, `ollama` y cualquier otro → `Unknown` / sin cuota
pub fn fetch_provider(provider: &str, now_s: i64) -> QuotaSnapshot {
    if std::env::var_os("SYMPHONY_NO_LIVE_QUOTAS").is_some() {
        return QuotaSnapshot::unknown(provider, now_s);
    }
    match provider {
        claude::PROVIDER_ID => claude::fetch(now_s),
        codex::PROVIDER_ID => codex::fetch(now_s),
        copilot::PROVIDER_ID => copilot::fetch(now_s),
        antigravity::PROVIDER_ID => antigravity::fetch(now_s),
        // Junie (sin endpoint de cuota), OpenCode (tier free sin ventanas) y Ollama (local, sin cuota).
        "junie" | "opencode" | "ollama" => QuotaSnapshot::unknown(provider, now_s),
        _ => QuotaSnapshot::unknown(provider, now_s),
    }
}

/// Caché en memoria por proveedor con TTL de 60 s (evita consultas en bucle).
#[derive(Debug)]
pub struct QuotaCache {
    ttl_secs: i64,
    entries: Mutex<HashMap<String, QuotaSnapshot>>,
}

impl Default for QuotaCache {
    fn default() -> Self {
        Self::new(CACHE_TTL_SECS)
    }
}

impl QuotaCache {
    pub fn new(ttl_secs: i64) -> Self {
        Self {
            ttl_secs: ttl_secs.max(0),
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn is_fresh(&self, snap: &QuotaSnapshot, now_s: i64) -> bool {
        now_s >= snap.fetched_at && (now_s - snap.fetched_at) < self.ttl_secs
    }

    /// Devuelve la fotografía en caché si sigue vigente en `now_s`.
    pub fn get_cached(&self, provider: &str, now_s: i64) -> Option<QuotaSnapshot> {
        let guard = self.entries.lock().ok()?;
        guard
            .get(provider)
            .filter(|s| self.is_fresh(s, now_s))
            .cloned()
    }

    /// Inserta o reemplaza una fotografía en el caché.
    pub fn insert(&self, snapshot: QuotaSnapshot) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.insert(snapshot.provider.clone(), snapshot);
        }
    }

    /// Todas las fotografías vigentes en memoria (lectura O(n) sin E/S para el router).
    pub fn fresh_all(&self, now_s: i64) -> HashMap<String, QuotaSnapshot> {
        let Ok(guard) = self.entries.lock() else {
            return HashMap::new();
        };
        guard
            .iter()
            .filter(|(_, snap)| self.is_fresh(snap, now_s))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Devuelve la entrada vigente o ejecuta `fetcher`, guarda el resultado y lo devuelve.
    pub fn get_or_fetch_with<F>(&self, provider: &str, now_s: i64, fetcher: F) -> QuotaSnapshot
    where
        F: FnOnce(i64) -> QuotaSnapshot,
    {
        if let Some(hit) = self.get_cached(provider, now_s) {
            return hit;
        }
        let fresh = fetcher(now_s);
        self.insert(fresh.clone());
        fresh
    }

    /// Devuelve la entrada vigente o consulta al proveedor real (con fallo silencioso a `Unknown`).
    pub fn get_or_fetch(&self, provider: &str, now_s: i64) -> QuotaSnapshot {
        self.get_or_fetch_with(provider, now_s, |t| fetch_provider(provider, t))
    }

    /// Consulta en paralelo los proveedores cuya entrada esté ausente o vencida, y actualiza el caché.
    pub fn fetch_all(&self, providers: &[&str], now_s: i64) -> Vec<QuotaSnapshot> {
        let mut results: HashMap<String, QuotaSnapshot> = HashMap::with_capacity(providers.len());
        let mut missing: Vec<&str> = Vec::new();
        for &p in providers {
            if let Some(hit) = self.get_cached(p, now_s) {
                results.insert(p.to_string(), hit);
            } else if !missing.contains(&p) {
                missing.push(p);
            }
        }
        if !missing.is_empty() {
            let fetched: Vec<QuotaSnapshot> = std::thread::scope(|scope| {
                let handles: Vec<_> = missing
                    .iter()
                    .map(|&p| (p, scope.spawn(move || fetch_provider(p, now_s))))
                    .collect();
                handles
                    .into_iter()
                    .map(|(p, h)| {
                        h.join()
                            .unwrap_or_else(|_| QuotaSnapshot::unknown(p, now_s))
                    })
                    .collect()
            });
            for snap in fetched {
                self.insert(snap.clone());
                results.insert(snap.provider.clone(), snap);
            }
        }
        providers
            .iter()
            .map(|&p| {
                results
                    .get(p)
                    .cloned()
                    .unwrap_or_else(|| QuotaSnapshot::unknown(p, now_s))
            })
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn cache_serves_within_60s_and_refreshes_after_ttl() {
        let cache = QuotaCache::default();
        let calls = AtomicUsize::new(0);
        let mk = |t: i64| {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            QuotaSnapshot {
                provider: "anthropic".into(),
                windows: vec![QuotaWindow {
                    label: "5h".into(),
                    used_pct: n as f64 * 10.0,
                    resets_at: None,
                    group: None,
                }],
                fetched_at: t,
                source: QuotaSource::Live,
                exhausted: false,
                exhausted_reason: None,
            }
        };

        let a = cache.get_or_fetch_with("anthropic", 1_000, mk);
        let b = cache.get_or_fetch_with("anthropic", 1_059, mk);
        assert_eq!(a, b);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // A los 60 s exactos el caché vence y vuelve a consultar.
        let c = cache.get_or_fetch_with("anthropic", 1_060, mk);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!((c.windows[0].used_pct - 20.0).abs() < 1e-6);
    }

    #[test]
    fn ten_percent_boundary_and_ollama_exemption() {
        let mk = |provider: &str, used_pct: f64| QuotaSnapshot {
            provider: provider.into(),
            windows: vec![QuotaWindow {
                label: "5h".into(),
                used_pct,
                resets_at: None,
                group: None,
            }],
            fetched_at: 100,
            source: QuotaSource::Live,
            exhausted: false,
            exhausted_reason: None,
        };
        // Exactamente 10 % restante (90 % usado): todavía permitido.
        assert!(!mk("anthropic", 90.0).is_blocked_for_auto(None));
        // Menos de 10 % restante (90.1 % usado): bloqueado.
        assert!(mk("anthropic", 90.1).is_blocked_for_auto(None));
        // Ollama nunca se bloquea por cuota aunque alguien inyecte un snapshot artificial.
        assert!(!mk("ollama", 100.0).is_blocked_for_auto(None));
        // Unknown nunca bloquea.
        assert!(!QuotaSnapshot::unknown("junie", 100).is_blocked_for_auto(None));
    }

    #[test]
    fn junie_opencode_and_ollama_are_unknown_without_io() {
        for p in ["junie", "opencode", "ollama"] {
            let snap = fetch_provider(p, 500);
            assert_eq!(snap.source, QuotaSource::Unknown, "{p}");
            assert!(snap.windows.is_empty(), "{p}");
            assert!(!snap.is_blocked_for_auto(None), "{p}");
        }
    }

    #[test]
    fn only_a_provider_without_quota_gets_the_estimated_usage() {
        let used = HashMap::from([
            ("moonshot".to_string(), 1_200_000),
            ("openai".to_string(), 50),
            ("ollama".to_string(), 50),
        ]);
        let with = |provider: &str, source: QuotaSource| {
            let mut snap = QuotaSnapshot::unknown(provider, 1);
            snap.source = source;
            let mut v = snap.to_ipc_json(None);
            attach_estimate(&mut v, &used);
            v["used_tokens_24h"].clone()
        };
        assert_eq!(with("moonshot", QuotaSource::Unknown), 1_200_000);
        assert!(with("junie", QuotaSource::Unknown).is_null());
        assert!(with("openai", QuotaSource::Cli).is_null());
        assert!(with("ollama", QuotaSource::Unknown).is_null());
    }

    #[test]
    fn ipc_json_includes_remaining_pct_and_local_reset() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let snap = QuotaSnapshot {
            provider: "anthropic".into(),
            windows: vec![QuotaWindow {
                label: "5h".into(),
                used_pct: 11.0,
                resets_at: Some(1_796_884_199),
                group: None,
            }],
            fetched_at: 1_796_880_000,
            source: QuotaSource::Live,
            exhausted: false,
            exhausted_reason: None,
        };
        let v = snap.to_ipc_json(Some(&conn));
        assert_eq!(v["provider"], "anthropic");
        assert_eq!(v["source"], "live");
        assert_eq!(v["windows"][0]["remaining_pct"], 89.0);
        assert!(v["windows"][0]["resets_at_local"].as_str().is_some());
    }
}
