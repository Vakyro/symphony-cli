# P19 · Orquestación automática

| Campo | Valor |
|---|---|
| Estado | EN CURSO; S1 implementado |
| Rama | symphony/48d7hajp/agent-109 (worktree aislado asignado) |
| Inicio / cierre | 2026-10-31 / pendiente |
| Agentes que trabajaron | codex/gpt-6 (S1, ADR e implementación) |
| Tag | Pendiente del integrador |
| Docs usados | PLAN §0–§7 y P19, ROADMAP-2026-10-29 § P19.S1, ADR-0024, CONSTRAINTS, STACK §58 |

## Pasos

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

## Qué funciona (verificado)

| Funcionalidad | Cómo se verificó | Resultado |
|---|---|---|
| Umbrales exactos 0.6 y 0.9; ausencia/error | Tests de cascada | Confirm en ambos bordes; fallback |
| Rangos, tipo, índice, probabilidades no finitas y suma | Tests del contrato | Rechazos y respuestas válidas |
| HTTP local y respuestas inválidas, truncadas o redirigidas | Servidor TcpListener en tests | Validación y fallback |
| Timeout total, incluso con bytes recibidos lentamente | Dos tests TcpListener | Escalate dentro del plazo |
| URL loopback y herencia parcial por proyecto | Tests de core y adaptador | Sin DNS ni destinos externos |

## Qué está roto o incompleto

No hay fallos conocidos en los crates afectados. Integración con perfiles,
planeador y delegación pendiente de P19.S2–S5; queda fuera de S1.

## Decisiones tomadas

- ADR-0024: backend opcional y HTTP solo de loopback; Laya externo sin Python en Symphony.
- Confianza mínima del lote para no autorizar respuestas menos seguras.
- HTTP mínimo sobre biblioteca estándar, con límites explícitos y rechazo de
  codificaciones no soportadas.

## Desviaciones del spec

| Documento y sección | Qué dice | Qué se hizo | Por qué |
|---|---|---|---|
| PLAN P19.S1 | Backend y umbrales pendientes | Aplicar ADR-0024 | Roadmap y encargo los resuelven |
| AGENTS / PLAN §4 | Gate completo y rama de fase | Sin xtask ni nueva rama | Encargo explícito: rama actual y gate del integrador |

## Dependencias agregadas

Ninguna dependencia externa nueva. Se reutilizan serde, serde_json, thiserror y
core. Cargo.lock no contiene cliente HTTP. STACK §58 reserva reqwest/rustls para
el futuro modo directo a proveedores, no para este adaptador. Según la alternativa
expresamente autorizada, se usa std::net::TcpStream y se documenta HTTP mínimo.

## Métricas

No se ejecutó Laya ni se midieron consumo, latencia de inferencia o calibración.

## Pruebas

Antes de cada comando Cargo se ejecutó
`unset $(env | grep -o '^SYMPHONY_[A-Z_]*')`.

- `cargo nextest run -p symphony-decision -p symphony-core`: **82 pasaron, 0 omitidos**.
- `cargo clippy -p symphony-decision -p symphony-core --all-targets -- -D warnings`: ✅.
- `cargo fmt --all`: ✅.
- `git diff --check`: ✅.
- Primer Clippy detectó unwrap en helper de integración fuera de contexto de test;
  se organizó el archivo en un módulo cfg(test), sin suprimir lints. Segundo pasó.
- Revisión propia de contrato, separación core/transporte, límites y fallback.
  Gate completo y revisión de integración: integrador.

## Estado final

S1 implementado y verificado por crate. Plan temporal de una sola fase actualizado;
no se commitea ni se borra. Sin proveedores reales, instalaciones, push o cambios
de rama.

## Notas para el siguiente agente

Continuar P19.S2 en otra sesión. Resolver la configuración con
`Config::decision_for_project`, crear el adaptador opcional y consumir únicamente
resultados validados. El servidor debe implementar el contrato documentado:
no se ha validado compatibilidad nativa con Laya. La cascada devuelve la política;
el llamador conserva el router determinista como fallback.
