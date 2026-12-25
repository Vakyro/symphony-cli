# ADR-0029 · Mensajes en cola en disco y cuota de Codex sin leer su token

- **Fecha:** 2026-12-24 · **Fase:** P25 (0.10.1) · **Estado:** aceptado
- **Cambia:** ADR-0027 §5 (excepción a A9) y ADR-0028 (cola en memoria, §5).

## 1. La cola de mensajes se guarda

Un mensaje para un agente ocupado vivía solo en memoria: si el daemon se cerraba antes del turno, se
perdía. Ahora se escribe en `queued_messages` (migración 011) antes de responder «en cola».

- La memoria sigue siendo la cola de trabajo; la tabla la respalda y se lee al arrancar.
- La fila se borra **después** de abrir el turno que la lleva. Si el daemon muere justo entre las
  dos cosas, el mensaje se repite. Se prefiere eso a perderlo.
- Al arrancar se entrega a los agentes que ya pueden recibirlo. A los demás les entra, primero que
  nada, con su siguiente turno.
- Los mensajes en cola ya no mantienen despierto al daemon: están a salvo, y los de un agente
  fallido le impedían apagarse.

### Agentes que el daemon dejó a medias

Al matar el daemon de verdad salió otro fallo: el agente quedaba `RUNNING` sin proceso, no aceptaba
mensajes y mantenía despierto al daemon. Al arrancar, los runs abiertos se cierran (`KILLED/CRASH`) y
los agentes `RUNNING`, `TESTING`, `WAITING_RESOURCE` o `PAUSED` pasan a `READY`. No se relanzan solos,
salvo que tengan un mensaje en cola. No agrega estados ni transiciones.

## 2. Codex informa su cuota por su propio CLI

Symphony leía el token de `~/.codex/auth.json`. Ese token vence y solo Codex lo renueva, así que la
cuota salía «desconocida» tras unos días sin usarlo. Ahora se pregunta a `codex app-server`
(`account/rateLimits/read`), que renueva la sesión por su cuenta y no gasta cuota.

La excepción a A9 queda para Claude (lee su archivo) y Copilot (le pide el token a `gh`), como hasta
ahora.

También se corrige una lectura equivocada: un plan `team` sin créditos extra se marcaba agotado
aunque le quedara cuota normal, y el router lo descartaba. Agotado es solo lo que Codex declara.

`codex app-server` está marcado como experimental. Si cambia, la cuota vuelve a «desconocida» y nada
más falla.

## 3. Lo que no se puede saber, se dice

Kimi, OpenCode y Junie no tienen un comando que informe la cuota; consultarla exigiría leer sus
credenciales, y A9 lo prohíbe. Se muestran los tokens que Symphony contó en las últimas 24 h en todos
los proyectos, marcados como estimados. Nunca un porcentaje, porque no se conoce el tope. Ese uso no
cambia la elección del router.
