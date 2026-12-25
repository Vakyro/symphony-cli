# ADR-0026 · Adjuntos, chat normal, Junie y Ollama

- **Estado:** Aceptado (plan P22 aprobado por Leo el 2026-12-09)
- **Fecha:** 2026-12-09
- **Autor:** claude-code · **Aprobado por:** Leo
- **Fase/paso:** P22.F0 (contrato), usado por P22.A1–A6
- **Plan:** [`docs/progress/PLAN-P22-2026-12-09.md`](../progress/PLAN-P22-2026-12-09.md)

## Contexto

Leo pidió cuatro cosas: imágenes y archivos en los prompts, un chat normal (sin worktree) con
la TUI a pantalla completa, y los proveedores Junie y Ollama. Los adjuntos tocan a todos los
adapters, así que el contrato se fija antes de repartir el trabajo entre agentes paralelos, para
que no choquen en `adapters/common`.

## Decisión

### 1. Adjuntos

- Tipo de dominio `symphony_core::Attachment { path, mime, kind, blake3? }`, con
  `kind = image | document | other` deducido de la extensión (`Attachment::from_path`). Es puro;
  el daemon lee, hashea (BLAKE3) y guarda el contenido en el object store, y llena `blake3`.
- `SpawnRequest.attachments: Vec<Attachment>`.
- `ProviderAdapter::frame_attachments(prompt, &[Attachment]) -> String`. Por omisión
  (`attachments_as_text`) cita las rutas al final del prompt para que el agente los lea con sus
  herramientas. Un adapter con soporte nativo (por ejemplo `codex -i <img>`) los pasa en
  `spawn_spec` y devuelve aquí solo los que no soporta.
- Si un proveedor no acepta documentos de forma nativa, el daemon puede convertirlos a texto con
  `pdftotext` o `pandoc` **si están en el PATH**, sin dependencias nuevas. Si no están, quedan
  citados por ruta.
- IPC: parámetro opcional `attachments: [Attachment]` en `agent.create`, `agent.send` y
  `chat.send`. Sin el parámetro, el comportamiento es el de antes (compatible con v1 del
  protocolo). CLI: `spawn --attach <ruta>` y `send --attach <ruta>`, repetibles.

### 2. Chat normal (`symphony talk`)

- Es una conversación **sin worktree, sin rama y sin commits**: no es un agente (no entra a la
  máquina de estados de `transitions.rs`). Se guarda en tablas propias con una migración nueva.
- En la TUI es una pestaña más dentro de la misma pantalla alterna (`ratatui::init`) y reutiliza el
  scroll propio, la captura de ratón y el bracketed paste que ya existen.
- Los archivos que el modelo genere durante un turno se escriben en
  `.symphony/talk-files/<conversación>/` y se muestran como tarjetas. Las imágenes se ven inline
  con `ratatui-image` (sixel, kitty o iTerm2, con halfblocks como respaldo).

### 3. Ollama

- El executor de Symphony lanza **procesos** (`ProcessSpec`). Para no romper eso, Ollama va por
  un puente interno: el adapter lanza `symphony ollama-chat`, un subcomando del propio binario
  que habla con la API HTTP de Ollama (`/api/chat` en streaming, imágenes en base64 en `images[]`)
  y escribe NDJSON por stdout. Así se cumple la decisión de Leo de usar la API directa (no
  `ollama run`) sin tocar el executor.
- El cliente HTTP es un `TcpStream` crudo contra loopback, igual que `crates/decision/src/http.rs`,
  sin `reqwest`. `base64` ya está en `Cargo.lock` como dependencia transitiva y se promueve a
  dependencia del workspace.
- Alcance P22: chat y tareas sin herramientas. Ollama como agente con tools (vía el harness de
  ADR-0019) queda para P23.

### 4. Junie

- Adapter de proceso como los demás, sobre el CLI `junie` (`~/.local/bin/junie.bat`) en modo
  headless. P22.A2 documenta primero los flags, el formato de salida y el resume en
  `docs/adapters/junie.md`. Si no hay modo headless, se para y se consulta a Leo.

### 5. Dependencias nuevas

| Crate | Para qué | Justificación |
|---|---|---|
| `ratatui-image` | Imágenes inline en la TUI | No hay alternativa en el stack actual; es del ecosistema de ratatui |
| `base64` (workspace) | Imágenes hacia la API de Ollama | Ya estaba como transitiva |

## Consecuencias

- Los 6 adapters existentes compilan sin cambios de comportamiento: usan el `frame_attachments`
  por omisión hasta que P22.A3 agregue el soporte nativo.
- `JunieAdapter` y `OllamaAdapter` quedan registrados en `providers::builtin` desde la Fase 0
  como esqueletos (`detect` responde «no instalado»), para que A1 y A2 trabajen cada uno solo en
  su crate.
- El chat normal no genera commits ni ramas, así que no aparece en `symphony agents`.
