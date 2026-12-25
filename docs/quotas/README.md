# Cuotas reales por proveedor (P22.F1)

Especificación para P22.A4 (`crates/daemon/src/quotas/`). Verificado el 2026-12-09 con las cuentas
de Leo: los tres endpoints HTTP respondieron 200 y `agy usage --json` respondió `SUCCESS`.

**Ninguno de estos endpoints está documentado públicamente.** Son los mismos que usan los
`/usage` y `/status` de cada CLI y pueden cambiar sin aviso. Reglas para A4:

- Cada fetcher falla en silencio: ante HTTP ≠ 200, JSON inesperado o credenciales ausentes devuelve
  `Unknown` y **nunca** tumba al daemon ni al router.
- Los tokens se leen del archivo del propio CLI **en el momento** de la consulta. No se copian, no
  se guardan en SQLite y no aparecen en logs (pasan por `core::redact`). Symphony no hace login.
- Caché de 60 s por proveedor. Sin consultas en bucle.
- Tests solo con respuestas grabadas en `fixtures/quotas/` (los ejemplos de abajo, sin ids), nunca
  contra la red.

## Modelo común

```rust
QuotaWindow { label: String, used_pct: f64, resets_at: Option<i64 /* epoch s */> }
QuotaSnapshot { provider: &str, windows: Vec<QuotaWindow>, fetched_at: i64, source: Live | Cli | Unknown }
```

Para el router, la cuota restante de un proveedor es la de la ventana más agotada:
`min(100 - used_pct)`.

## Claude (`anthropic`)

- `GET https://api.anthropic.com/api/oauth/usage`
- Headers: `Authorization: Bearer <claudeAiOauth.accessToken>` y `anthropic-beta: oauth-2025-04-20`.
- Token: `~/.claude/.credentials.json` → `claudeAiOauth.accessToken`. En macOS puede estar en el
  Keychain; si falta el archivo, el resultado es `Unknown`. El token expira; si responde 401, el
  resultado es `Unknown` y no se intenta refrescar.
- Respuesta (campos usados):

```json
{ "five_hour":  { "utilization": 11.0, "resets_at": "2026-12-10T06:29:59.659049+00:00" },
  "seven_day":  { "utilization": 22.0, "resets_at": "2026-12-11T13:59:59.659076+00:00" },
  "seven_day_opus": null, "seven_day_sonnet": null,
  "extra_usage": { "is_enabled": false } }
```

- `utilization` es el **porcentaje usado** (0–100). Las ventanas `seven_day_opus` y
  `seven_day_sonnet` se agregan solo cuando no son `null`. Hay muchas claves con nombre en clave
  (`tangelo`, `amber_ladder`…) que se ignoran.

## Codex (`openai`)

- `GET https://chatgpt.com/backend-api/wham/usage`
- Headers: `Authorization: Bearer <tokens.access_token>` y `chatgpt-account-id: <tokens.account_id>`.
- Token: `~/.codex/auth.json` → `tokens.access_token` y `tokens.account_id`.
- Respuesta:

```json
{ "plan_type": "team",
  "rate_limit": { "allowed": true, "limit_reached": false,
    "primary_window":   { "used_percent": 0, "limit_window_seconds": 18000,  "reset_at": 1796888061 },
    "secondary_window": { "used_percent": 8, "limit_window_seconds": 604800, "reset_at": 1797029660 } },
  "credits": { "has_credits": false } }
```

- `primary_window` corresponde a 5 h y `secondary_window` a la semana. El nombre de cada ventana se
  deriva de `limit_window_seconds`, no del orden. Si `limit_reached` es `true`, el proveedor está
  agotado aunque `used_percent` diga otra cosa.

## Copilot (`github`)

- `GET https://api.github.com/copilot_internal/user`
- Header: `Authorization: token <gh auth token>`. El token se obtiene ejecutando `gh auth token`
  como proceso, sin leer archivos de `gh`.
- Respuesta (campos usados):

```json
{ "copilot_plan": "individual", "access_type_sku": "free_educational_quota",
  "quota_reset_date": "2027-01-01",
  "quota_snapshots": {
    "chat": { "unlimited": true, "percent_remaining": 100.0, "has_quota": true },
    "premium_interactions": { "unlimited": false, "percent_remaining": 100.0, "entitlement": 200 } } }
```

- Por cada snapshot con `unlimited: false` se genera una ventana con `used_pct = 100 - percent_remaining`
  y `resets_at = quota_reset_date`. Los AIC que muestra el CLI ("0 / 200 AIC") están en
  `premium_interactions`. **Hay que verificarlo:** la captura se cortó antes de esa clave, así que A4
  debe grabar el fixture completo antes de escribir el parser.

## Antigravity (`google`): no necesita ingeniería inversa

- `agy usage --json` (proceso, ~1 s). Respuesta: `{"status":"SUCCESS","response":"<TSV>"}`, donde
  `response` tiene una línea por ventana:

```
Gemini Models	Weekly Limit Remaining	100%	2026-12-17T02:34:42Z
Gemini Models	Five Hour Limit Remaining	100%	2026-12-10T07:34:42Z
Claude and GPT models	Weekly Limit Remaining	89%	2026-12-11T04:29:32Z
Claude and GPT models	Five Hour Limit Remaining	100%
```

- Columnas: grupo, ventana, **porcentaje restante** y reset en ISO-8601 (puede venir vacío). Hay dos
  grupos con cuota separada; el grupo correcto se aplica según el modelo (`gemini-*` contra
  `claude-*`/`gpt-*`).
- `agy usage` devuelve exit code 2 aunque responda `SUCCESS`, así que el exit code no se usa como
  señal de error.

## Junie (`junie`): sin endpoint de cuota

- No se encontró un endpoint de cuota. Los logs de `~/.junie/logs` solo muestran
  `ingrazzio-cloud-prod.labs.jb.gg/v1/{responses,decisions}` (inferencia). Los créditos que muestra
  el CLI parecen calcularse en local.
- P22.A2 revisa si `junie` tiene un subcomando de uso en modo headless. Si no, el resultado es
  `Unknown`, con tokens contados por Symphony (`UsageSource::ESTIMATED`).

## OpenCode y Ollama

- OpenCode con el tier free no tiene ventanas, así que el resultado es `Unknown`.
- Ollama es local y no tiene cuota; nunca se excluye por cuota.

## Uso en el router (A4)

- Un proveedor con menos de 10 % restante en cualquier ventana se excluye de la elección automática,
  igual que `EXHAUSTED`. Se puede pedir explícitamente con `switch`.
- `symphony usage --live` y `symphony providers` muestran las ventanas con el porcentaje restante y
  el reset en hora local.
