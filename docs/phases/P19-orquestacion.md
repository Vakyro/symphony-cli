# P19 · Orquestación automática

| Campo | Valor |
|---|---|
| Estado | EN CURSO; S1–S5 implementados (S3 sin cambios), S6 con la lista de paridad hecha y sus huecos abiertos, S7 pendiente |
| Rama | symphony/48d7hajp/agent-110 (worktree aislado asignado) |
| Inicio / cierre | 2026-10-31 / pendiente |
| Agentes que trabajaron | codex/gpt-6 (S1, ADR e implementación) · kimi-cli/kimi (S2) · antigravity/gemini-4-argon (S6) |
| Tag | Pendiente del integrador |
| Docs usados | PLAN §0–§7 y P19, ROADMAP-2026-10-29 § P19.S1–S2 y S6, ADR-0024, CONSTRAINTS, STACK §58 |

## Pasos

### P19.S4 · Delegación y *effort* — ✅ (2026-11-09, claude-code)

- **Qué se hizo:** `crates/daemon/src/delegation.rs`. Por tarea se pregunta una sola vez al modelo
  de decisión: tipo de trabajo (`Choice` entre `@code/@reasoning/@fast/@docs`) y esfuerzo
  (`Score` de 3 niveles: barato, producido, razonado). Cada respuesta pasa por la cascada de
  ADR-0024 **por separado**: confianza > 0.9 se usa; 0.6–0.9 se usa pero queda marcada «a
  confirmar» (el usuario la ve en el plan que aprueba); < 0.6, sin backend o con error decide el
  clasificador determinista (`automatic_profile` + `deterministic_effort`). Si el modelo falla una
  vez, el resto del plan va directo al determinista (no se espera N timeouts).
- **Profile resultante** (`profile_for`): barato → `@cheap`; razonado → `@best-reasoning`; producido
  → por tipo (`@best-coding`, `@reasoning`, `@fastest`, `@docs`). El effort pedido por el usuario
  manda sobre el del modelo.
- **El effort también cambia cómo trabaja el agente**, no solo con qué modelo: la descripción de la
  tarea lleva una línea de instrucción por nivel.
- **Lote:** `BatchRequest.delegations` (por id de tarea del plan); sin entrada, la tarea usa
  `execution` como antes. `batch::plan_tasks` da los mismos ids que usa el lote.
- **Verificación:** 6 pruebas de `delegation::tests` (parseo, extremos, determinista, confianza
  alta/media/baja, effort forzado, modelo caído).
- **Nota (comportamiento previo, no cambia):** un agente dependiente resuelve su profile cuando
  arranca (`switch_to_profile`) y queda como `EXACT`; el `requested_profile_id` solo se ve mientras
  espera.

### P19.S5 · `/orchester` — ✅ (2026-11-09, claude-code)

- **Flujo:** `orchester.plan` crea un planeador (`@best-reasoning`, S3) con `plan_only`: su prompt
  (`plan::plan_only_prompt`) le pide SOLO escribir el plan con ids `[A1]` y `(needs: ...)`, y no
  ejecutar ni abrir fases; una marca `<task>.only` junto al plan evita que `advance_plan` lo avance
  o lo borre. `orchester.status` lee el plan (válido) y, con `delegate`, la delegación de S4.
  `orchester.launch` crea el lote con **la delegación que el usuario vio**. Sin aprobación no se
  lanza nada (ROADMAP S5).
- **Superficies:** `symphony orchester "<qué>" [--effort] [--profile] [-y] [--max-parallel]` (CLI) y
  `/orchester <qué>` en el chat de la TUI (Enter lanza, Esc descarta). Es el primer `/comando`
  que el chat intercepta; el resto del hueco S6 (#3) sigue abierto.
- **Archivos:** `crates/daemon/src/{orchester,delegation}.rs`, handlers en `server.rs`,
  `plan.rs` (`plan_only_*`), `batch.rs`, `crates/cli/src/orchester.rs`,
  `crates/tui/src/orchester.rs`, `app.rs`, `ui.rs`; `CreateAgent.plan_only`.
- **Verificación:** L2 con fake-agents de punta a punta (`orchester_plans_without_running_then_launches_the_batch_with_its_delegation`,
  `orchester_refuses_to_launch_an_unfinished_plan`), 3 pruebas de TUI y 4 de CLI/daemon.

### P19.S1 (enmienda) · Autoarranque de Laya — ✅ (2026-11-09, claude-code)

ADR-0025. `[decision] autostart = true` hace que `symphonyd` lance el puente
(`examples/laya-bridge/laya_bridge.py`, incluido en el binario) y lo detenga al apagarse; si el
puerto ya responde no lanza otro. Un checkpoint (`multilingual`) y `max_loaded=1`: ~1.7 GB en vez
de ~4.9 GB. Verificado con Laya real: ~0.4 s por decisión en CPU.

### P19.S1 · Modelo de decisión — ✅

- **Agente:** codex/gpt-6 · **Fecha:** 2026-10-31.
- **Diseño previo:** ADR-0024 aceptado por delegación de Leo; commit documental
  `docs: [P19.S1] ADR-0024 modelo de decisión local`.
- **Qué se hizo:** crate `symphony-decision` añadido al workspace. Preguntas y
  decisiones Choice/Score/Noul, validación de rangos, tipos, correspondencia
  posicional y distribuciones (suma 1 ± 1e-6); confianza de la alternativa elegida.
  Resultado validado encapsulado y trait DecisionModel. Cascada pura Act > 0.9,
  Confirm entre 0.6 y 0.9 inclusive, Escalate por debajo o ante ausencia/error.
  Los lotes toman la menor confianza.
- **Transporte:** POST JSON HTTP/1.1 con TcpStream, solo IPs literales de
  loopback; sin DNS, proxies, credenciales o redirecciones. Timeout positivo
  total, recalculado antes de cada operación. Cabeceras limitadas a 16 KiB y
  cuerpo a 1 MiB. Content-Length obligatorio; chunked y compresión no admitidos
  producen error y fallback. Contrato y limitaciones en `crates/decision/README.md`.
- **Configuración:** core contiene solo datos y validación; sección [decision]
  con backend none|http, url y timeout_ms, desactivada por defecto.
  `Config::decision_for_project` hereda campos globales y aplica únicamente los
  presentes del proyecto; archivo opcional. No se modifica el router ni el daemon.
- **Archivos clave:** `Cargo.toml`, `Cargo.lock`, `crates/decision/`,
  `crates/core/src/decision.rs`, `crates/core/src/config.rs`,
  `crates/core/src/lib.rs`, `CLAUDE.md`, STATUS, SESSIONS y esta bitácora.
- **Commit de implementación:** `feat: [P19.S1] implementar decisiones tipadas y backend HTTP local`
  (consultar historial por título).

### P19.S2 · Perfiles `@best-coding/@best-reasoning/@fastest/@cheap/@automatic` — ✅

- **Agente:** kimi-cli/kimi · **Fecha:** 2026-10-31.
- **Qué se hizo:** los cinco perfiles nuevos son profiles más sobre el sistema
  existente (misma tabla `profile_models`, mismos mecanismos de elección), no un
  sistema paralelo. Los modelos elegibles se resuelven al iniciar la sesión del
  agente y al cambiar de modelo (nunca por mensaje), solo entre modelos con
  créditos (salud distinta de EXHAUSTED/AUTH_ERROR).
- **Migración y siembra:** `migrations/009_p19_profiles.sql` registra los cinco
  profiles con pesos derivados de `@code/@reasoning/@fast/@conserve` (editables
  como los demás); `crates/store/src/lib.rs` sube `user_version` a 9 y
  `crates/daemon/src/routing.rs` (`PROFILES` a 15 entradas, `traits` siembra
  `profile_models` con puntajes derivados).
- **Router:** `symphony_router::automatic_profile` es un clasificador
  determinista (texto de tarea en es/en) que resuelve `@automatic` a
  `@reasoning/@fast/@docs/@code` según la tarea.
- **Daemon (resolución y cascada):** `Choose` gana campos `task` y `decide`;
  `routing::choose` resuelve `@automatic` con el clasificador y, con backend de
  decisión configurado (`[decision]`, heredable por proyecto; ADR-0024), pregunta
  una Choice entre los elegibles y aplica la cascada: Act usa la elección;
  Confirm, Escalate o error conservan el puntaje determinista del router. Sin
  backend, todo sigue siendo el router determinista con pesos por perfil.
  `Runtime`/`Executor` pasan el texto de la tarea y el modelo de decisión;
  `serve` construye `HttpDecisionModel` con fallback al router.
- **Archivos clave:** `migrations/009_p19_profiles.sql`,
  `crates/router/src/lib.rs`, `crates/router/src/tests.rs`,
  `crates/daemon/src/routing.rs`, `crates/daemon/src/executor.rs`,
  `crates/daemon/src/runtime.rs`, `crates/daemon/src/server.rs`,
  `crates/store/src/lib.rs`, `crates/store/src/tests.rs`,
  `crates/daemon/Cargo.toml`.
- **Commits:** `feat(routing): [P19.S2] perfiles de orquestación automática en
  router y migración` y `feat: [P19.S2] resolución de @automatic y cascada del
  backend de decisión`.

### P19.S6 · Chat principal con paridad Claude Code — ✅

- **Agente:** antigravity/gemini-4-argon · **Fecha:** 2026-11-04.
- **Qué se hizo:** auditoría código a código de las 20 capacidades de Claude Code
  (edición con diff, lectura/búsqueda, shell, plan mode, lista de tareas, slash
  commands, `/compact`, `/init`, memoria `CLAUDE.md`, permisos, subagentes, MCP,
  hooks, skills, reanudar sesión, imágenes, streaming, interrupción con `Esc`,
  historial de entrada y cambio de modelo) contrastadas con el estado actual del
  chat general (`Screen::Chat`) en `docs/research/paridad-claude-code.md`,
  citando archivos y funciones verificados (`crates/tui/src`,
  `crates/daemon/src/{executor.rs,chat_merge.rs,skills.rs,context_mcp.rs,server.rs,views.rs,plan.rs}`,
  `crates/cli/src/{mcp.rs,harness.rs}` y `crates/adapters/*`).
- **Huecos priorizados (resumen):**
  - *Alta (agente que edita y responde bien)*:
    1. `Esc` en `Screen::Chat` (`App::chat_key`) sale a `Screen::Home` y
       `Runtime::stop` marca el agente como `Cancelled` terminal; falta
       interrumpir solo el turno activo dejando el chat en `Ready`.
    2. `parse_standard_hook` solo extrae `tool_input.command`, por lo que
       `Read`/`Edit`/`Write`/`Grep`/`Glob` no muestran ruta ni `+N −M` en
       `tool_line` de `Screen::Chat` (ni se consulta `agent.diff` en el chat).
    3. Escribir `/comando` en `Screen::Chat` (`App::chat_send`) envía el texto
       literal al modelo en vez de ejecutar `/compact`, `/init`, `/clear`,
       `/model`, `/diff`, `/help` u `/orchester`.
    4. Inyectar `AGENTS.md`/`CLAUDE.md` y `.symphony/skills/` en el harness
       para proveedores distintos de Claude (`skills::catalog` y `skill_prefix`
       hoy solo cubren `anthropic`/`openai`).
    5. Añadir cursor móvil e historial de prompts (`↑`/`↓`) en `chat_input`.
  - *Media*: vista previa/despliegue de `stdout`/`stderr` de `shell` en el chat;
    `/compact` universal vía `symphony_assembler::assemble`; `plan mode`
    conmutable en `Screen::Chat`; abrir `Screen::ModelPicker` con profiles
    (`@best-coding`, etc.) desde el chat; autocompletado `@archivo`.
  - *Baja*: streaming de bloques `thinking`/`reasoning`; herramienta `todo` en
    el chat; confirmación interactiva de permisos en TUI; adjuntar imágenes.
- **Archivos clave:** `docs/research/paridad-claude-code.md`,
  `docs/phases/P19-orquestacion.md`.
- **Pendientes:** implementación de las tareas priorizadas de alta y media
  prioridad en sesiones siguientes de P19.S6, y pasos P19.S3–S5.

## Qué funciona (verificado)

### P19.S2

| Funcionalidad | Cómo se verificó | Resultado |
|---|---|---|
| Cinco perfiles nuevos eligen lo esperado con fixtures de modelos | Tests del router (uno por perfil) | `@best-coding/@best-reasoning/@fastest/@cheap` puntúan según pesos derivados |
| Exclusión de modelos sin créditos | Tests del router con salud EXHAUSTED y AUTH_ERROR | Esos modelos nunca se eligen |
| Clasificador `@automatic` | Tests del router por rama (es/en) | Resuelve a `@reasoning/@fast/@docs/@code` según la tarea |
| Migración 009 y 15 profiles | Tests de store | `user_version` 9; los cinco nuevos integrados |
| `@automatic` resuelve al iniciar sesión y al cambiar modelo | Test del daemon por filtro de nombre | Elige el perfil según el texto de la tarea |
| Cascada del backend de decisión | Tests del daemon con modelo de decisión | Act usa la elección; Confirm/Escalate o error conservan el router |

### P19.S1

| Funcionalidad | Cómo se verificó | Resultado |
|---|---|---|
| Umbrales exactos 0.6 y 0.9; ausencia/error | Tests de cascada | Confirm en ambos bordes; fallback |
| Rangos, tipo, índice, probabilidades no finitas y suma | Tests del contrato | Rechazos y respuestas válidas |
| HTTP local y respuestas inválidas, truncadas o redirigidas | Servidor TcpListener en tests | Validación y fallback |
| Timeout total, incluso con bytes recibidos lentamente | Dos tests TcpListener | Escalate dentro del plazo |
| URL loopback y herencia parcial por proyecto | Tests de core y adaptador | Sin DNS ni destinos externos |

## Qué está roto o incompleto

No hay fallos conocidos en los crates afectados. Integración con el
planeador y la delegación pendiente de P19.S3–S5; queda fuera de S2.

## Decisiones tomadas

- ADR-0024: backend opcional y HTTP solo de loopback; Laya externo sin Python en Symphony.
- Confianza mínima del lote para no autorizar respuestas menos seguras.
- HTTP mínimo sobre biblioteca estándar, con límites explícitos y rechazo de
  codificaciones no soportadas.
- P19.S2: los cinco perfiles son profiles más sobre el sistema existente (misma
  tabla `profile_models`), con pesos/puntajes derivados de `@code/@reasoning/
  @fast/@conserve` y editables como los demás; no es un sistema paralelo.
- P19.S2: la elección entre modelos elegibles solo ocurre al iniciar la sesión
  del agente y al cambiar de modelo (nunca por mensaje) y solo entre modelos
  con créditos (salud distinta de EXHAUSTED/AUTH_ERROR).
- P19.S2: con backend de decisión configurado, la cascada aplica la elección
  solo en Act; Confirm, Escalate y error conservan el puntaje determinista del
  router. Sin backend, el comportamiento es idéntico al de antes.

## Desviaciones del spec

| Documento y sección | Qué dice | Qué se hizo | Por qué |
|---|---|---|---|
| PLAN P19.S1 | Backend y umbrales pendientes | Aplicar ADR-0024 | Roadmap y encargo los resuelven |
| AGENTS / PLAN §4 | Gate completo y rama de fase | Sin xtask ni nueva rama | Encargo explícito: rama actual y gate del integrador |
| PLAN P19.S2 | «backend de decisión: Confirm y Escalate usan el puntaje determinista» | Implementado exactamente así | — |

## Dependencias agregadas

P19.S2: ninguna dependencia externa nueva; `symphony-daemon` depende ahora del
crate workspace `symphony-decision` (código propio).

P19.S1: ninguna dependencia externa nueva. Se reutilizan serde, serde_json, thiserror y
core. Cargo.lock no contiene cliente HTTP. STACK §58 reserva reqwest/rustls para
el futuro modo directo a proveedores, no para este adaptador. Según la alternativa
expresamente autorizada, se usa std::net::TcpStream y se documenta HTTP mínimo.

## Métricas

No se ejecutó Laya ni se midieron consumo, latencia de inferencia o calibración.

## Pruebas

Antes de cada comando Cargo se ejecutó
`unset $(env | grep -o '^SYMPHONY_[A-Z_]*')`.

P19.S2 (shell efectivamente PowerShell: `;` y `$LASTEXITCODE`):

- `cargo nextest run -p symphony-router -p symphony-store`: **95 pasaron** (0 fallos).
- `cargo nextest run -p symphony-daemon -E 'not(binary(daemon))' p19`: ✅ (filtro
  por nombre de tests P19.S2 del daemon).
- `cargo clippy -p symphony-router -p symphony-store -p symphony-daemon --all-targets -- -D warnings`: ✅ (0 warnings).
- `cargo fmt --all -- --check`: ✅.

P19.S1:

- `cargo nextest run -p symphony-decision -p symphony-core`: **82 pasaron, 0 omitidos**.
- `cargo clippy -p symphony-decision -p symphony-core --all-targets -- -D warnings`: ✅.
- `cargo fmt --all`: ✅.
- `git diff --check`: ✅.
- Primer Clippy detectó unwrap en helper de integración fuera de contexto de test;
  se organizó el archivo en un módulo cfg(test), sin suprimir lints. Segundo pasó.
- Revisión propia de contrato, separación core/transporte, límites y fallback.
  Gate completo y revisión de integración: integrador.

## Estado final

S1 y S2 implementados y verificados por crate (95 tests router+store, tests P19
del daemon, Clippy y fmt en verde). Plan temporal de una sola fase actualizado;
no se commitea ni se borra. Sin proveedores reales, instalaciones, push o cambios
de rama. Gate completo e integración: integrador.

## Notas para el siguiente agente

Continuar P19.S3 (planeador) en otra sesión. Los perfiles `@best-coding/
@best-reasoning/@fastest/@cheap/@automatic` ya son profiles normales: el
planeador puede referenciarlos sin mecanismo nuevo. Para la delegación (S4),
`routing::choose` ya acepta el texto de la tarea y el modelo de decisión opcional;
reutilizar esa firma. El servidor de decisión debe implementar el contrato
documentado: no se ha validado compatibilidad nativa con Laya.
