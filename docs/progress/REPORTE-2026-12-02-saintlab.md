# Uso real de Symphony 0.9.0 en Saint Labs · 2026-12-02

Orquestador: Claude Code. Laptop Windows 11, olas de máximo 2 agentes. Proyecto: monorepo pnpm (`SaintLab/plataforma`).

## Uso

| # | Modelo | Tarea | Resultado real | Estado que mostró |
|---|---|---|---|---|
| 1 | `openai/gpt-6.1-sol` (Codex) | Modo app PWA y flujos funcionales | 6 commits, `check:task` verde; integrado | FAILED |
| 2 | `google/gemini-4-argon-high` (Antigravity) | Auditoría de seguridad | No arrancó, sin cambios | FAILED |
| 3 | `openai/gpt-6-sol` (Codex) | Relevo de la auditoría | 1 commit con 6 P0/P1 corregidos; integrado | FAILED |
| 4 | `openai/gpt-6.1-sol` (Codex) | Paleta y animaciones | 3 commits; Claude terminó el resto | READY (tope de tareas), luego `stop` |

`symphony usage` al cierre: `openai/gpt-6-sol` 2 runs, 9 325 629 tokens de entrada; `openai/gpt-6.1-sol` 3 runs informados, 16 757 473 de entrada. En ambos la salida informada es **0**. No se usaron Copilot, Kimi ni OpenCode.

## Problemas

| ID | Problema | Efecto | Rodeo usado | Arreglo propuesto |
|---|---|---|---|---|
| SYM-01 | Catálogo de Antigravity fijo (`gemini-4-argon-*`); `agy` ofrece Gemini 4 Neon/Carbon/Hydrogen. `providers refresh` no lo cambia | Agente muerto al arrancar (`agy` código 1, "model ... is not recognized") | Reasignar a Codex | Descubrir modelos con `agy models` |
| SYM-02 | El motivo de FAILED repite el primer bloqueo aunque, tras `switch`, el agente haya commiteado (#1, #3) | El estado no sirve para saber si hay trabajo útil | Revisar `git log` y correr checks a mano | Actualizar estado y motivo en cada run; distinguir "bloqueado en verificación" de "falló" |
| SYM-03 | Worktrees bajo `.symphony/worktrees/<ULID>/agent-NNN/` pasan MAX_PATH con pnpm | Vitest: `ERR_PACKAGE_IMPORT_NOT_DEFINED #module-sync-enabled`; detuvo a #1 y #3 | `virtual-store-dir-max-length=40` en `.npmrc` | Rutas de worktree cortas o aviso al crear en Windows |
| SYM-04 | El worktree nace sin `node_modules` | #3 falló su primera verificación | Instalar a mano | Hook de preparación por proyecto |
| SYM-05 | `symphony send` a Codex solo funciona entre turnos | No se pudo avisar de SYM-03 a media tarea | Arreglar el entorno y `switch` al mismo modelo | Encolar el mensaje para el siguiente turno |
| SYM-06 | Sesión de Codex con tope de 3 tareas | #4 se pausó sin hacer las animaciones | `switch` al mismo modelo | Compactar y continuar solo, o hacer configurable el tope |
| SYM-07 | No hay comando para listar modelos; `-m codex/gpt-5.x` falla y los de Codex se llaman `openai/*` | Se consultó `symphony.db` por SQL | Consulta a la tabla `models` | `symphony providers models` y ejemplos correctos en `--help` |
| SYM-08 | `symphony stop` quitó al agente de `agents` y borró su worktree | Parecía trabajo perdido; la rama conservaba los commits | `git merge` de la rama | Avisar qué rama queda; mantener el agente como STOPPED |
| SYM-09 | `usage` informa 0 tokens de salida en runs de Codex "informado" | Costo subestimado | Ninguno | Revisar el parseo de uso |
| SYM-10 | Junie no es proveedor | No se pudo usar | Fuera de la sesión | Adaptador de Junie en backlog |
| SYM-11 | No acepta la carpeta sin git propio dentro de un repo que la ignora | Hubo que crear un repo en la subcarpeta antes de `init` | `git init` + commit base | Mensaje claro u opción de inicializarlo |

SYM-11 se previó antes de lanzar agentes (Symphony necesita worktrees); no se observó el error.

## Fuera de Symphony

Correr `agy` directo con `--dangerously-skip-permissions` lo bloqueó el clasificador de permisos de Claude Code. Para usar Antigravity hay que arreglar SYM-01 o agregar la regla de permiso.

## Lo que sí funcionó

- Aislamiento por rama: los 3 merges con trabajo tuvieron un solo conflicto (`apps/api/src/app.ts`).
- `switch` reanudó agentes detenidos conservando el worktree.
- La auditoría en un agente aparte encontró 2 P0 reales.
