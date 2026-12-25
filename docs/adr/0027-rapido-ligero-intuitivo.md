# ADR-0027 · Rápido, ligero e intuitivo (P23)

- **Estado:** Aceptado por delegación de Leo (2026-12-24: «tienes mi permiso para hacer de todo»)
- **Fecha:** 2026-12-24
- **Autor:** claude-code
- **Plan:** [`docs/progress/PLAN-P23-2026-12-24.md`](../progress/PLAN-P23-2026-12-24.md)

## 1. La cola de comandos pesados cubre el `shell` del harness

Los hooks ven esa herramienta como `mcp__…`, que se clasifica como red, y varios CLIs no tienen
hooks. El broker pide turno con `op.begin` antes de lanzar un comando pesado y avisa con `op.end`.
Además cada comando hereda `CARGO_BUILD_JOBS`, `NEXTEST_TEST_THREADS` y `VITEST_MAX_WORKERS`
calculados según la RAM (60 % de la RAM, 1.5 GB por proceso, repartido entre los slots).

## 2. `WAITING_PROVIDER` se reanuda solo

Cada 60 s se evalúa el router para quienes esperan. Si hay un modelo utilizable, se cambia a él
por la ruta normal de `switch`. Con `failover = NONE` no se toca.

## 3. El tope de tareas no detiene al agente

Con `phase_start = "auto"` (por defecto), llegar a `compact_every_tasks` abre una sesión nueva con
el handoff completo. Con `phase_start = "ask"` sigue pidiendo la decisión, como antes (enmienda
ADR-0013 D2).

## 4. Interrumpir no es detener

`agent.interrupt` mata el proceso del turno, cierra el run y deja al agente `READY`. No agrega
estados ni transiciones.

## 5. Las cuotas reales leen credenciales: excepción a A9

> Desde ADR-0029 Codex sale de esta excepción: informa su cuota por su propio CLI.

`CONSTRAINTS.md` A9 prohíbe leer tokens de los proveedores. P22.A4 (plan aprobado por Leo el
2026-12-09, «Cuotas exactas») lee al vuelo el token de Claude y el de Codex para consultar el
endpoint de uso de su propia cuenta. La excepción queda limitada a eso:

- Solo lectura, solo el endpoint de uso, caché de 60 s.
- El token no se guarda, no se registra y no viaja en argumentos de proceso.
- Solo al pedirlo el usuario (`usage --live`, `providers`, `/proveedores`), nunca en segundo plano.
- `SYMPHONY_NO_LIVE_QUOTAS=1` lo apaga.
