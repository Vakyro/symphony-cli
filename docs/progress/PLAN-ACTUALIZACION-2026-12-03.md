# Actualización 2026-12-03 (P21): chat, agentes efímeros y RAM

Rama: `phase/p21-chat-y-agentes-efimeros` (sale de `phase/p19-orquestacion`). Sin merge a `main`.
Fuente: pedido de Leo y `REPORTE-2026-12-02-saintlab.md` (SYM-01…11).

## Reporte de uso: problemas, soluciones y estado

| ID | Solución | Estado |
|---|---|---|
| SYM-01 | Leer el catálogo con `agy models` (con caché) | Hecho |
| SYM-02 | Actualizar estado y motivo en cada run; separar «bloqueado al verificar» de «falló» | Pendiente |
| SYM-03 | Rutas cortas: `worktrees/<6 letras>/<nombre>` | Hecho |
| SYM-04 | Hook de preparación por proyecto (p. ej. `pnpm install`) al crear el worktree | Pendiente |
| SYM-05 | Encolar `send` para el siguiente turno de Codex | Pendiente |
| SYM-06 | El tope es `compact_every_tasks` en `[plan]`: subirlo en el proyecto; falta que continúe solo | Pendiente (hay ajuste manual) |
| SYM-07 | `symphony providers models` | Hecho |
| SYM-08 | `stop` dice qué rama queda | Hecho |
| SYM-09 | `usage` muestra «—» en vez de un 0 falso | Hecho (solo presentación) |
| SYM-10 | Adaptador de Junie | Backlog |
| SYM-11 | Mensaje claro u opción para carpeta ignorada sin git propio | Pendiente |

## Pedidos de Leo

| Pedido | Qué se hizo |
|---|---|
| `/` y `@` en la caja de texto | Autocompletado de comandos (con cualquier modelo) y de archivos del proyecto; `/agente <nombre>`; `$` para skills de Codex |
| Quitar la pantalla de agentes | Eliminada; barra lateral en el chat con los agentes activos (`Ctrl+↑↓`, `Ctrl+O`) |
| Agentes sin numeración, efímeros | Nombre musical; al terminar dejan una línea en `.symphony/SYMPHONY.md` y se borran worktree y memoria. La rama queda |
| Jev gratis (Laya) funcionando | Modelo en subproceso bajo demanda; `HF_HUB_OFFLINE`; `timeout_ms = 30000` |
| OpenCode gratis | De Zen solo se registran `*-free` y `big-pickle` |
| Poca RAM, 6 agentes | Laya en reposo 1.6 GB → 29 MB; agentes de Claude en segundo plano con `--strict-mcp-config` (sin los MCP del usuario) |

## Límites conocidos

- Un agente retirado ya no admite `symphony merge` ni revisión: su rama se integra con git.
- Los agentes en segundo plano de Claude no ven los MCP personales.
- No se midió el consumo real con 6 agentes a la vez (requiere prueba en vivo, gasta cuota).
