# Qué CLIs soportar: inventario y decisiones (2026-11-11)

- **Estado:** decisiones tomadas en conversación; **ninguna implementada**. Pendientes marcados con ⛔ Leo.
- **Alcance:** inventario de los CLIs mencionados por Leo, estado actual en Symphony, y criterios para decidir cuáles soportar cuando Symphony sea un producto para terceros.
- **Fuente de la lista:** un ranking de CLIs pegado por Leo (sin verificar en esta sesión). Los datos de precio y de capacidades de cada CLI **no están verificados**; hay que confirmarlos antes de decidir.

## 1. Contexto

Symphony ya da soporte a seis proveedores: Claude Code, Codex, Kimi Code, Antigravity (`agy`), Copilot y OpenCode (ver [README](../../README.md)).

Leo quiere que Symphony sea un producto que usen muchas personas, y que la mayoría de los CLIs funcionen sin problema. Eso cambia el criterio: ya no se trata de qué suscripción pagar, sino de cuánto cuesta mantener cada soporte y qué se promete a cada usuario.

## 2. Inventario

Estado: **✅ ya soportado** · **🔀 cubierto indirectamente por OpenCode** (los modelos se alcanzan con OpenCode, sin adapter propio) · **🟡 candidato** · **⏸️ no ahora** · **❓ sin verificar**.

### Ranking pegado por Leo

| # | CLI | Fabricante | Estado en Symphony | Comentario |
|---|---|---|---|---|
| 1 | Droid | Factory | 🟡 candidato de pago | Muy citado en benchmarks de terminal. Requiere suscripción propia. |
| 2 | Claude Code | Anthropic | ✅ | Adapter completo. |
| 3 | OpenCode | Anomaly | ✅ | Adapter completo; es también la puerta a muchos modelos. |
| 4 | Codex CLI | OpenAI | ✅ | Adapter completo. |
| 5 | OpenHands CLI | All Hands AI (open source) | 🟡 candidato | Open source, sandbox, flujo issue → PR. |
| 6 | Amp | Sourcegraph | 🟡 candidato de pago | Multi-repositorio y nube. Pago por créditos. |
| 7 | Grok Build | xAI | 🟡 candidato de pago | Subagentes en paralelo. Requiere cuenta xAI. |
| 8 | Kiro CLI | AWS | ⏸️ | Spec-driven y AWS. Orientado a autonomía, choca con el chat de Symphony. |
| 9 | Cline | Cline (open source) | 🟡 candidato | Plan/Act y tablero. Open source. |
| 10 | Aider | Aider (open source) | 🟡 candidato **prioritario** | Git nativo, funciona con modelos locales y gratuitos. Costo de prueba bajo. |
| 11 | Goose | Block (open source) | 🟡 candidato **prioritario** | Extensible por MCP, ejecución local. Open source. |
| 12 | Devin CLI | Cognition | ⏸️ | Autónomo para tareas bien definidas; de pago. |
| 13 | GitHub Copilot CLI | GitHub | ✅ | Adapter completo. |
| 14 | Kimi Code | Moonshot AI | ✅ | Adapter completo. |
| 15 | Qwen Code | Alibaba | 🔀 | Modelos Qwen alcanzables por OpenCode. |
| 16 | Crush | Charm | ⏸️ | Poca validación. Cubierto por OpenCode en modelos. |
| 17 | Continue CLI | Continue | ⏸️ | Revisar mantenimiento actual. |
| 18 | Kilo Code CLI | Kilo | 🔀 | Modelos alcanzables por OpenCode. CLI menos pulida que la versión IDE. |
| 19 | Command Code | — | ⏸️ | Poco validado a gran escala. |
| 20 | Antigravity CLI | Google | ✅ | Ya soportado como `agy`. |
| 21 | Pi | — | 🔀 | Funciones muy limitadas. |
| 22 | DeepSeek Harness | DeepSeek | 🔀 | Framework, no producto. Modelos DeepSeek alcanzables por OpenCode. |
| 23 | CodeWhale | — | ⏸️ | TUI en Rust, poca validación independiente. |
| 24 | Reasonix | — | ⏸️ | Muy vertical (DeepSeek, ejecuciones largas). |

### Extras pegados por Leo

| CLI | Estado | Comentario |
|---|---|---|
| MUSE | ❓ | Leo lo pidió; no tengo información verificada de que tenga CLI. |
| Junie | ❓ | Agente de JetBrains, pensado para el IDE; confirmar si tiene CLI con modo headless. |

## 3. Criterios para decidir qué soportar

1. **Modo headless con salida estructurada.** Sin eso, el adapter es caro y frágil.
2. **Cuota accesible para el usuario.** Gratuita o de bajo costo tiene prioridad. Un CLI de pago solo entra si hay usuarios que lo usan.
3. **Modelos no cubiertos por OpenCode.** Si OpenCode ya da esos modelos, el adapter solo aporta el harness.
4. **ToS que permitan uso automatizado y distribución** (ver §5). Esto es un bloqueo, no un criterio de prioridad.
5. **Mantenimiento del CLI.** Versiones que cambian rápido aumentan el costo de mantener el adapter.

## 4. Niveles de soporte propuestos

| Nivel | Qué promete Symphony | Requisito |
|---|---|---|
| **Completo** | Eventos, resume, handoff y cuota | Adapter nativo, fixtures, pruebas de contrato y prueba live mantenida |
| **Básico** | Puede correr tareas y cambiar de proveedor | Adapter genérico por configuración, pruebas de contrato |
| **Comunidad** | Sin garantía | Adapter externo que pase la suite de contrato |

Opciones de implementación que siguen abiertas:

- **Adapter genérico por comando** (configuración declarativa): cubre muchos CLIs con poco código, pero pierde eventos finos, handoff confiable y detección de cuota.
- **Plugin de proveedor:** hoy diferido por [ADR-0015](../adr/0015-plugins-procesos-aislados.md) (el host rechaza `provider-adapter`). Requiere un ADR nuevo para abrirlo.

## 5. Bloqueo: términos de uso

[tos.md](tos.md) registra que Leo aceptó el riesgo solo para **uso personal** (2026-09-24). Si Symphony se distribuye, cada proveedor debe revisarse por escrito. Según ese documento, la revisión de ToS la decide Leo, no el agente.

Punto a favor: Symphony no extrae ni almacena credenciales; cada usuario inicia sesión con el CLI oficial.

## 6. Decisiones tomadas (2026-11-11)

1. **No comprar suscripciones nuevas por ahora.** La decisión de qué pagar depende del uso real de cada usuario, no de la lista.
2. **Symphony se trata como producto para terceros.** Esto activa la revisión de ToS como requisito previo a anunciar soporte.
3. **Se adopta la matriz de niveles** (§4) como marco de promesa de soporte.
4. **No se añaden adapters nuevos todavía.** El siguiente paso es definir el criterio de selección con datos de uso.
5. **Los candidatos prioritarios para una primera ola** (si Leo lo confirma): Aider y Goose, por ser open source y probables de probar sin costo.

## 7. Pendientes

- ⛔ Leo: decidir los CLIs del nivel completo (propuesta: los 6 actuales más los que tengan más usuarios).
- ⛔ Leo: revisar el ToS de cada proveedor del nivel completo antes de distribuir.
- ⛔ Leo: decidir si se abre un ADR para plugins de proveedor o se empieza por adapter genérico.
- Verificar: capacidades, precios y modo headless de los CLIs marcados ❓ y 🟡.
- Medir: qué proveedores usan los usuarios de Symphony (cuando haya usuarios).

## 8. Fuentes

- [tos.md](tos.md): términos de uso de los CLIs.
- [modelos-2026-10.md](modelos-2026-10.md): modelos disponibles por proveedor.
- [cli-p11.md](cli-p11.md): comparativa de Kimi, Copilot y Antigravity.
- [cli-opencode.md](cli-opencode.md): comportamiento de OpenCode.
- [ADR-0015](../adr/0015-plugins-procesos-aislados.md): plugins y proveedores diferidos.
