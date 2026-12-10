# Junie CLI (JetBrains) — investigación para el adapter (`P22.A2`)

Versión verificada: **Junie 26.12.1 (`4289.3`)**, Windows 11, 2026-12-09.
Fuentes: inspección de `~/.local/bin/junie.bat`, `~/.local/share/junie/current`, archivos no sensibles de `~/.junie/` (`settings.json`, `sessions/index.jsonl`, `sessions/*/events.jsonl`, `logs/`), documentación oficial embebida en el CLI (`bundled-agents/junie-cli-docs.md`), pruebas locales sin gasto de cuota (`--version`, `--help`, `list-models`, errores de validación) y **una sola** ejecución headless real con `junie-lite` (`responde ok`, costo `$0.0`). Nunca se leyó `dpapi_credentials` ni ningún token.

Decisión de arquitectura: [ADR-0026](../adr/0026-adjuntos-chat-normal-junie-ollama.md).

---

## 1. Instalación y binario en Windows

- **Shim en PATH:** `%USERPROFILE%\.local\bin\junie.bat` (`JUNIE_MANAGED_SHIM`).
- **Datos del instalador:** `%JUNIE_DATA%` (por defecto `%USERPROFILE%\.local\share\junie`).
  - Versión activa: `%JUNIE_DATA%\current` (texto plano, p. ej. `4289.3`).
  - Ejecutable nativo (`jpackage` + JVM embebida): `%JUNIE_DATA%\versions\<ver>\junie\junie.exe`.
- **Cómo opera `junie.bat`:** resuelve la versión (`--use-version=<ver>` → `JUNIE_VERSION` → `current`), crea una carpeta temporal `%TEMP%\junie-restart.*` para `/restart` (exit code `100`), exporta `EJ_RUNNER_PWD=%CD%` y `JUNIE_SHIM_PATH`, y lanza `junie.exe %*`.
- **Por qué `detect` y `spawn` deben preferir `junie.exe` directo (igual que `opencode.exe` evita `opencode.cmd`):**
  1. Evita el wrapper `cmd.exe` y los directorios temporales `junie-restart.*`.
  2. Permite detectar la versión rápido si se lee `current` o con `junie.exe --version` (~1–2 s con `stdin` cerrado).
  3. **Salida de `junie.exe --version`:**
     - stdout: `Junie version: 26.12.1 (4289.3)`
     - stderr: `Junie 26.12.1 (4289.3) (pid=<pid>): log file: <ruta>`
- **Nota sobre el cuelgue previo de `junie --help`:** al invocar `junie.exe --help` con `stdin` cerrado (`Stdio::null()`) y timeout de 15 s respondió en ~2 s con código `0`. Sin stdin cerrado o cuando el shim entra sin tarea puede iniciar el arranque interactivo.

---

## 2. Invocación headless y paso del prompt

**Sí existe modo headless nativo.** No usa subcomando (`run`/`exec`), sino flags sobre `junie`:

| Necesidad | Comando / Flags |
|---|---|
| Turno headless (prompt por stdin) | `junie --skip-update-check --disable-plan-mode --input-format=json --output-format=json-stream --project=<worktree> [--model=<id>]` |
| Continuar sesión headless | Añadir `--session-id=<session-id>` (también acepta `junie://sessions/<id>` o `sessionId` en el JSON de stdin) |
| Abrir sesión interactiva (`attach`) | `junie --session-id=<session-id> --resume --project=<worktree> [--model=<id>]` |
| Versión | `junie --version` |
| Listar modelos disponibles | `junie list-models` (devuelve JSON por stdout y sale con `0`) |
| Confiar en `.junie` del worktree | `--trust-project` (en memoria, sin persistir marcador en `~/.junie/trust`) |
| MCP por invocación | `--mcp-location=<dir>` (carpeta con `mcp.json`, formato `{"mcpServers": { ... }}`) y `--mcp-default-locations=<true\|false>` |
| Skills por invocación | `--skill-location=<dir>` y `--skill-default-locations=<true\|false>` |
| Config extra por invocación | `--config-location=<archivo.json>` y `--config-default-locations=<true\|false>` |
| Límite de pasos / herramientas | `--max-steps=<n>`, `--allowed-tools=<lista>` (solo no interactivo), `--system-prompt=<texto>` |

### Prompt por `stdin` (`--input-format=json`)

- **Trampa verificada:** si se llama a `junie --output-format=json-stream` o `junie --input-format=text --output-format=json-stream` sin `<task>` ni `--task` y con `stdin` vacío, Junie **abre la TUI interactiva** (`Starting…`) en lugar de fallar.
- Con **`--input-format=json`**, Junie lee un objeto JSON de `stdin` hasta EOF con esquema:
  ```
  CliInput(task, merge, rebase, codeReview, debug, orchestrated, sessionId)
  ```
  - Enviar `{"task":"<prompt>"}` por `stdin` y cerrar `stdin` fuerza modo headless de manera inequívoca, evita pasar el prompt como argumento (requisito de `contract.rs` y `LEARNINGS` Test B) y preserva saltos de línea, comillas y Unicode sin problemas de shell en Windows.
  - Si el JSON es inválido o no trae `task`, sale con código `1` y mensaje explícito en `stderr` sin iniciar la TUI.
- **Mensajes a media tarea (`encode_user_message`):** `None`. En modo headless lee `stdin` una vez hasta EOF; los turnos siguientes se envían reanudando con `--session-id=<id>`.

---

## 3. Formato de salida (`--output-format=json-stream`)

NDJSON por `stdout` (una línea JSON por evento). En `stderr` siempre sale al arrancar:
```text
Junie 26.12.1 (4289.3) (pid=18288): log file: C:\Users\...\log-....log
```
Esta línea de `stderr` es informativa y **no** debe clasificarse como error.

### Captura real verificada (`fixtures/junie/stream.jsonl`)

Comando ejecutado una sola vez en carpeta temporal limpia con `junie-lite` y `{"task":"responde ok"}` por `stdin` (exit code `0`, duración total ~33 s incluyendo arranque JVM, costo `0.0`):

```json
{"type":"session","timestamp":1796877712518,"sessionId":"session-261209-204149-4k2m"}
{"type":"step","timestamp":1796877730110,"name":"TASK RESULT","details":"ok\n\n### Changes\n- No project changes requested.\n\n### Verification\n- Not run; no project action was requested."}
{"type":"result","timestamp":1796877732012,"name":"Responder con un simple «ok»","result":"ok\n\n### Changes\n- No project changes requested.\n\n### Verification\n- Not run; no project action was requested.","changes":[],"llmUsage":[{"model":"junie-lite/gpt-6-luna","calls":7,"cost":0.0,"inputTokens":2303,"cacheInputTokens":10037,"cacheCreateTokens":14621,"outputTokens":647}],"status":"completed"}
```

### Mapeo a `AgentEvent` de Symphony

| Evento `json-stream` | Campos relevantes | Traducción en Symphony |
|---|---|---|
| `type: "session"` | `sessionId` | `AgentEvent::SessionStarted { cli_session_id: Some(sessionId), model: None }` |
| `type: "step"` | `name`, `details` | Si `name == "TASK RESULT"`: se ignora para evitar duplicar el texto final que llega inmediatamente en `result.result`. Otros `step` (acciones intermedias) pueden mapearse si traen nombre/herramienta o texto de progreso no vacío. |
| `type: "result"` | `result`, `changes`, `llmUsage`, `status`, `error` | 1) Si `status` indica error o viene `error`, emitir `ProviderError`. 2) Si `result` no está vacío, emitir `AssistantText { text }`. 3) Por cada archivo en `changes` (cuando existan), emitir `FileModified`. 4) Si `llmUsage` trae entradas, sumar `inputTokens + cacheInputTokens + cacheCreateTokens` → `TurnUsage { context_tokens }`. 5) Emitir `TurnFinished { last_message: Some(result) }`. |
| `type: "error"` (defensivo) | `message` / `error` | Clasificar con `parse_error` (o `FailureType::ProviderError` por defecto para no perder fallos). |

*Nota sobre los eventos en disco:* `~/.junie/sessions/<sessionId>/events.jsonl` guarda el formato interno completo (`SessionA2uxEvent` con `ToolBlockUpdatedEvent`, `TerminalBlockUpdatedEvent`, `FileChangesBlockUpdatedEvent`, `LlmResponseMetadataEvent`, `ContextWindowReportEvent`, `ResultBlockUpdatedEvent`), distinto del formato resumido de `--output-format=json-stream`.

---

## 4. Sesiones en `~/.junie` y resume

- Índice de sesiones: `~/.junie/sessions/index.jsonl`, una línea JSON por sesión:
  ```json
  {"sessionId":"session-261209-204149-4k2m","createdAt":...,"updatedAt":...,"projectDir":"...","taskName":"...","lastPromptAt":...}
  ```
- Cada sesión vive en `~/.junie/sessions/<sessionId>/` con `summary.json`, `settings.json`, `state.json`, `events.jsonl` y `transcript.md`.
- El `sessionId` lo asigna Junie con formato `session-YYMMDD-HHMMSS-<4chars>` y lo emite en la primera línea de `json-stream` (`type: "session"`).
- Para continuar la conversación en un turno nuevo: pasar `--session-id=<sessionId>`. Junie restaura el historial y el estado persistido.
- **No se leen credenciales:** el estado de autenticación (`auth_status`) queda en `AuthStatus::Unknown`, igual que `OpenCodeAdapter` (CONSTRAINTS A9: nunca leer `dpapi_credentials` ni `secure_credentials.json`).

---

## 5. Modelos (`list-models`, Junie Lite y Qwen 3.6)

`junie list-models` devuelve un JSON con el catálogo vigente para la cuenta (fixture en `fixtures/junie/list-models.json`):

```json
{
  "models": [
    { "id": "junie-lite", "displayName": "Junie Lite", "efforts": ["high"], "defaultEffort": "high", "default": false },
    { "id": "gpt-6.1-terra", "displayName": "GPT-6.1 Terra", "efforts": ["none","low","medium","high","xhigh","max"], "defaultEffort": "low", "default": true }
  ],
  "default": "gpt-6.1-terra",
  "defaultEffort": "low"
}
```

- **Junie Lite (`junie-lite`):** tier gratuito incluido con toda cuenta JetBrains (`cost: 0.0` en `llmUsage`). Id canónico en Symphony: `junie/junie-lite`.
- **Sobre Qwen 3.6:** en `junie 26.12.1`, **no existe un id de modelo `qwen*` en `list-models`**. Al revisar las sesiones previas (`~/.junie/sessions/session-261113-104221-kpqn/`) y la documentación oficial embebida (`Junie Lite`), se comprobó que `Qwen/Qwen3.6-27B-FP8` era el modelo interno detrás del tier `junie-lite` en noviembre de 2026; actualmente `junie-lite` corre sobre `junie-lite/gpt-6-luna`. JetBrains documenta explícitamente que el modelo subyacente de `junie-lite` puede cambiar sin aviso y que los flujos deben apuntar al tier `junie-lite`.
- **Estrategia para `list_models` en el adapter:**
  - Incluir siempre `junie/default` (sin `--model`, usa el configurado en Junie) y `junie/junie-lite` como respaldo seguro si aún no hay caché.
  - Leer/refrescar la salida JSON de `junie list-models` mediante caché local en `~/.symphony/cache/junie-models.json` (mismo patrón no bloqueante que `OpenCodeAdapter` para no frenar el arranque del daemon).
  - Mapear cada entrada `{ id, displayName }` a `ModelInfo { id: "junie/<id>", cli_model_id: id, display_name: "Junie · <displayName>" }`.

---

## 6. Uso, créditos y cuotas

- **No existe subcomando headless de uso/créditos.** Los únicos subcomandos de `junie` son `update`, `list-models`, `cache`, `teleport-session` y `continue-session`.
- `/stats` (alias `/usage`, `/cost`, `/quota`, `/balance`, `/credits`) funciona únicamente como slash command interactivo (TUI y ACP).
- Esto confirma lo registrado en `docs/quotas/README.md` (P22.F1): Junie no expone cuota en modo headless; Symphony estima el uso con los tokens reportados en `result.llmUsage`.

---

## 7. Adjuntos (imágenes y archivos)

- En TUI interactiva Junie soporta `@<ruta>` y arrastrar imágenes (PNG/JPEG), y en ACP materializa adjuntos bajo `~/.junie/acp-prompt-attachments/`.
- En CLI headless **no hay un flag de línea de comandos para pasar imágenes o archivos** (tampoco un campo de adjuntos en `CliInput`).
- Por tanto, `JunieAdapter` mantiene el `frame_attachments` por omisión (`attachments_as_text`, ADR-0026), que anexa las rutas de los adjuntos al final del prompt para que el agente los inspeccione con sus herramientas.

---

## 8. Errores, códigos de salida y hooks

### Errores verificados en vivo

- **Modelo inexistente** (`exit code 1`, `fixtures/junie/error-modelo.txt`):
  `Junie failed with the message: Invalid model: <id>`
- **Entrada JSON inválida / sin tarea** (`exit code 1`, `fixtures/junie/error-input.txt`):
  `Cannot parse input JSON: ...` / `No task found in the input JSON: CliInput(...)`
- **Tarea vacía** (`exit code 1`):
  `The task text is empty. Specify a task for Junie...`

### Categorías de error documentadas en Junie (`StopFailure`)

Junie clasifica fallos de proveedor con las siguientes claves (compatibles con Claude Code):
- `rate_limit` (HTTP 429) → `FailureType::TempRateLimit` (`transient: true`)
- `authentication_failed` (HTTP 401, login faltante/token inválido) → `FailureType::Auth`
- `billing_error` (créditos agotados / cuota / `quota` / `insufficient credits`) → `FailureType::DailyQuota` o `AccountLimit`
- `server_error` (5xx / timeout) → `FailureType::ProviderError`
- `max_output_tokens` → `FailureType::ModelLimit`
- `Invalid model` / `model_not_found` → `FailureType::ModelUnavailable`
- `model_refused`, `country_forbidden`, `invalid_request` → `FailureType::ProviderError` / `Unknown`

### Hooks y trabajo futuro

- Junie 26.12.1 soporta hooks compatibles con el esquema de Claude Code (`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`, `StopFailure`, `SessionEnd`) vía `--config-location` (en EAP). Para P22.A2 seguimos el patrón mínimo y determinista de `OpenCodeAdapter` (`supports_hooks() = false`), dejando la integración de hooks por invocación como mejora futura una vez estabilizada fuera de EAP.

---

## 9. Sin verificar todavía (para L3 con permiso de Leo)

- Forma exacta en `json-stream` de pasos intermedios con ejecución de herramientas (comandos de terminal y ediciones de archivo) y estructura exacta de los objetos dentro de `result.changes[]` (en la ejecución mínima `responde ok` devolvió `changes: []`).
- Errores reales de cuota agotada y autenticación vencida en `json-stream` / `stderr` (la clasificación en `parse_error` se basa en las categorías documentadas de `StopFailure` y patrones estándar).
- Continuación multi-turno real con `--session-id` en modo headless (verificado en documentación oficial y `--help`, sin consumir una segunda ejecución real en esta fase).
