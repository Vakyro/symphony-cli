# P22.A4 · Cuotas reales por proveedor

| Campo | Valor |
|---|---|
| Estado | COMPLETADO EN WORKTREE (pendiente de integración en `phase/p22-multimodal-junie-ollama`) |
| Rama base | `phase/p22-multimodal-junie-ollama` (`04a79a7`) |
| Inicio / cierre | 2026-12-09 / 2026-12-10 |
| Agente | `antigravity/gemini-4-neon` |
| Docs usados | `docs/quotas/README.md`, `docs/adr/0026-adjuntos-chat-normal-junie-ollama.md`, `docs/progress/PLAN-P22-2026-12-09.md`, `CONSTRAINTS.md` |

## Qué se hizo

### Fase 1 · Fixtures y módulo `crates/daemon/src/quotas/`
- Fixtures sanitizados (sin ids ni correos) en `fixtures/quotas/`: `claude.json`, `codex.json`, `copilot.json` y `antigravity.json`.
- Módulo `crates/daemon/src/quotas/` registrado en `crates/daemon/src/lib.rs`:
  - `mod.rs`: `QuotaWindow`, `QuotaSnapshot`, `QuotaSource` (`Live | Cli | Unknown`), `QuotaCache` en memoria con TTL de 60 s (`fetch_all` en paralelo, `fresh_all` sin E/S), serialización IPC con `% restante` y reset local (`to_ipc_json`, `list_to_ipc_json`, `attach_to_providers`).
  - `http.rs`: transporte HTTPS vía `curl` del sistema y ejecución acotada de procesos (`gh`, `agy`).
  - `time.rs`: parser puro ISO-8601 / RFC 3339 / `YYYY-MM-DD` (sin crates externos) y formateo de reinicio en hora local vía `strftime('%Y-%m-%d %H:%M', ?1, 'unixepoch', 'localtime')` de SQLite (con respaldo determinista UTC).
  - `claude.rs`: `GET https://api.anthropic.com/api/oauth/usage` con token leído al vuelo desde `~/.claude/.credentials.json` (`claudeAiOauth.accessToken`) y header `anthropic-beta: oauth-2025-04-20`.
  - `codex.rs`: `GET https://chatgpt.com/backend-api/wham/usage` con credenciales leídas al vuelo desde `~/.codex/auth.json`; etiquetas derivadas de `limit_window_seconds`; marca agotado si `limit_reached == true`, `allowed == false` o si un plan de workspace (`team`, `workspace`, `business`, `enterprise`) tiene `credits.has_credits == false`.
  - `copilot.rs`: `GET https://api.github.com/copilot_internal/user` con token obtenido vía proceso `gh auth token`; genera ventanas para entradas con `unlimited: false` (`used_pct = 100 - percent_remaining`).
  - `antigravity.rs`: proceso `agy usage --json` ignorando exit code 2 cuando el JSON responde `"status": "SUCCESS"`; separa los dos grupos (`Gemini Models` vs `Claude and GPT models`).
  - `junie`, `opencode` y `ollama` devuelven `Unknown`/sin cuota sin E/S.

### Fase 2 · Integración en router, runtime, daemon y CLI
- `crates/daemon/src/routing.rs`:
  - `Choose.quotas` recibe las fotografías vigentes por proveedor.
  - `apply_live_quotas` excluye de la elección automática (`!allow_reserve`) a modelos/proveedores con `< 10 %` restante en alguna ventana aplicable (filtrando por grupo en Antigravity) o marcados `exhausted` (`limit_reached`, `allowed: false`, workspace sin créditos) como `RejectReason::Exhausted` (quedando también fuera de los elegibles enviados al backend de decisión / Laya).
  - Ollama nunca se excluye ni altera por cuota; `QuotaSource::Unknown` no toca la salud en base; cooldowns/errores vigentes (`AUTH_ERROR`, `OFFLINE`, `RATE_LIMITED`, `THROTTLED`) se respetan; con `>= 10 %` restante o en elección manual (`allow_reserve = true` / `Execution::Exact` / `switch` explícito) no se bloquea.
- `crates/daemon/src/runtime.rs`:
  - `Runtime` mantiene `quotas: Arc<QuotaCache>` (TTL 60 s).
  - `Runtime::evaluate` inyecta las cuotas vigentes en memoria (`fresh_quotas()`, sin E/S).
  - `Runtime::refresh_quotas` consulta en `spawn_blocking` usando el caché de 60 s.
- `crates/daemon/src/server.rs` (cambio mínimo):
  - Nuevo método IPC `usage.live` (consulta en vivo con caché de 60 s y reinicios en hora local).
  - `providers.list` / `providers.refresh` adjuntan el bloque `quota` a cada proveedor (si llega `"live": true`, refresca previamente el caché para los proveedores `READY`; sin `live`, adjunta lo vigente en caché sin bloquear).
  - `request_deadline` amplía a 15 s el plazo de `usage.live` y `providers.list`/`providers.refresh` con `live: true`.
- `crates/cli/src/quotas.rs` + `crates/cli/src/main.rs`:
  - `symphony usage --live` muestra tabla por proveedor/ventana con `% restante` y `RESET (LOCAL)`.
  - `symphony providers` envía `live: true` y rellena la columna `CUOTA` con `% restante` por ventana y reinicio local (`sin cuota (local)` para Ollama, respaldo a la salud en base ante `unknown`).

## Decisión de transporte HTTPS (`curl` del sistema)

- `deny.toml` y `CONSTRAINTS.md` prohíben agregar clientes HTTP de red (`reqwest`, `ureq`, `hyper`) al workspace.
- Para los tres endpoints HTTPS de solo lectura (Claude, Codex, Copilot) se invoca el binario `curl` del sistema (preinstalado en Windows 10+, macOS y Linux) con:
  - `--config -`: los encabezados `Authorization` y `chatgpt-account-id` se pasan por `stdin` y nunca aparecen en argumentos del proceso ni en logs; se rechazan `\r`, `\n`, `\0` en headers para evitar inyección de directivas.
  - `--max-time 5 --connect-timeout 3` más tope de proceso en Rust y drenado acotado de stdout/stderr.
  - Redacción de stderr con `symphony_core::redact` antes de emitir logs de depuración.
  - Resolución exclusiva dentro de `PATH` (`resolve_in_path`): en Windows evita que `CreateProcess` recurra a `System32\curl.exe` cuando un test aísla `PATH`, preservando el aislamiento sin red de la suite L2.
  - Fallo silencioso ante cualquier error (binario ausente, timeout, HTTP != 200, JSON inesperado) → `QuotaSource::Unknown`.

## Archivos clave
- `fixtures/quotas/{claude,codex,copilot,antigravity}.json`
- `crates/daemon/src/quotas/{mod,http,time,claude,codex,copilot,antigravity}.rs`
- `crates/daemon/src/lib.rs`, `crates/daemon/src/routing.rs`, `crates/daemon/src/runtime.rs`, `crates/daemon/src/server.rs`
- `crates/cli/src/quotas.rs`, `crates/cli/src/main.rs`, `crates/cli/tests/providers.rs`

## Pendientes / notas para integración
- Ninguna dependencia nueva agregada al workspace.
- Sin llamadas de red ni pruebas live (`SYMPHONY_LIVE`) ejecutadas; todos los tests corren con fixtures o `PATH` aislado / `SYMPHONY_NO_LIVE_QUOTAS=1`.
- Pendiente de auditoría cruzada de P22.A4 y verificación manual en vivo de `symphony usage --live` / `symphony providers` con permiso de Leo (especialmente la clave `premium_interactions` de Copilot señalada en `docs/quotas/README.md`).
