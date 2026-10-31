# P19 · Orquestación automática

| Campo | Valor |
|---|---|
| Estado | EN CURSO |
| Rama | symphony/48d7hajp/agent-108 (worktree aislado asignado) |
| Inicio / cierre | 2026-10-31 / pendiente |
| Agentes que trabajaron | codex/gpt-6 (S1, ADR) |
| Tag | Pendiente |
| Docs usados | PLAN §0–§7 y P19, ROADMAP-2026-10-29 § P19.S1, CONSTRAINTS A6/A7/A8, STACK §58 |

## Pasos

### P19.S1 · Modelo de decisión — 🟡

- **Agente:** codex/gpt-6 · **Fecha:** 2026-10-31
- **Qué se hizo:** fase 1 de la sesión: ADR-0024 aceptado por delegación de Leo. Define contrato tipado, Laya como proceso separado, configuración opcional, loopback, cascada y fallback determinista. Registrado en la lista de ADRs de CLAUDE.md.
- **Archivos clave:** `docs/adr/0024-modelo-de-decision.md`, `CLAUDE.md`, esta bitácora, `docs/progress/STATUS.md` y `docs/progress/SESSIONS.md`.
- **Cómo se verificó:** revisión documental contra roadmap y restricciones; `git diff --check` antes del commit.
- **Commits:** commit documental `docs: [P19.S1] ADR-0024 modelo de decisión local` (consultar historial por título).
- **Pendiente:** fase 2: crate `decision`, configuración core, pruebas y fila del crate en CLAUDE.md. P19.S1 no se declara implementado.

## Qué funciona (verificado)

| Funcionalidad | Cómo se verificó | Resultado |
|---|---|---|
| Contrato documental y umbrales inclusivos de confirmación | Revisión contra encargo y roadmap | ADR explícito: 0.6 y 0.9 → Confirm |

## Qué está roto o incompleto

| Problema | Impacto | Cómo reproducir | Plan / issue |
|---|---|---|---|
| Implementación aún pendiente | El runtime conserva el router anterior | No existe `crates/decision` | P19.S1, fase 2 del plan temporal |

## Decisiones tomadas

- ADR-0024: backend opcional, contrato independiente y HTTP solo de loopback; Laya externo sin Python en Symphony.

## Desviaciones del spec

| Documento y sección | Qué dice | Qué se hizo | Por qué |
|---|---|---|---|
| PLAN P19.S1 / STATUS anterior | Backend y umbrales pendientes de Leo | Se documentan decisiones ya aprobadas | ROADMAP § P19.S1 y encargo actual los resuelven |
| AGENTS / PLAN §4 | Gate completo y rama de fase | Sin xtask ni nueva rama | Encargo explícito: rama aislada actual; gate del integrador |

## Dependencias agregadas

Ninguna. `Cargo.toml` y STACK §58 no incluyen un cliente HTTP; Tokio sí está permitido. La fase 2 debe resolver el transporte con dependencias permitidas y verificar su framing/timeout; no asumir autorización para añadir reqwest.

## Métricas

No se ejecutó Laya ni se midieron latencia, consumo o calibración.

## Pruebas

- Verificación documental: `git diff --check`.
- Sin Cargo: esta fase solo cambia documentación; el gate completo corresponde al integrador.

## Estado final

ADR escrito antes de implementar. Fase 1 documental terminada; P19.S1 sigue en curso.
Sin código, proveedores reales, instalaciones ni cambios de rama.

## Notas para el siguiente agente

Ejecutar solo la fase 2 del plan temporal cuando Symphony abra la siguiente sesión. Leer ADR-0024; implementar y probar bordes/fallback. Antes de cada comando Cargo, ejecutar `unset $(env | grep -o '^SYMPHONY_[A-Z_]*')`. Usar Git Bash y las herramientas write/edit para archivos. No commitear ni borrar el plan temporal.
