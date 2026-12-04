# Descubrimiento de CLIs e adapters automáticos (2026-11-11)

- **Estado:** propuesta documentada; **nada implementado**. Pendientes marcados con ⛔ Leo.
- **Relacionado:** [proveedores-soporte-2026-11.md](proveedores-soporte-2026-11.md) (inventario y niveles de soporte), [ADR-0015](../adr/0015-plugins-procesos-aislados.md) (plugins diferidos).
- **Pregunta de origen:** ¿Symphony puede escanear la computadora del usuario para ver qué CLIs de agentes de IA tiene instalados, y si uno no tiene adapter, generar uno genérico al momento o uno completo automáticamente?

## 1. Lo que ya existe

- Cada adapter implementa `detect()` (trait `ProviderAdapter` en `crates/adapters/common/src/lib.rs`). `crates/daemon/src/providers.rs` tiene `detect_all()`, y `crates/cli/tests/providers.rs` prueba los estados `NOT_FOUND` y `LOGIN_REQUIRED`.
- PLAN P05.S6 define el registro de proveedores: al arrancar, detectar CLIs y llenar las tablas `providers` y `models`.
- Lo que **no** existe: un escaneo de CLIs **desconocidos**. Hoy solo se detectan los seis que tienen adapter.

## 2. Barrido de CLIs instalados

**Propuesta:** `symphony providers scan` (y opcionalmente al primer arranque, con confirmación).

Cómo funcionaría:

1. **Catálogo de nombres conocidos.** Lista de ejecutables de los CLIs del inventario (`claude`, `codex`, `kimi`, `agy`, `copilot`, `opencode`, `aider`, `goose`, `cline`, `droid`, `amp`, `grok`, `kiro-cli`, `devin`, `qwen`, `crush`, `kilo`, etc.). Se busca en `PATH` y en rutas habituales de instalación de npm, pipx y cargo. Solo se ejecuta lo que está en el catálogo.
2. **Versión sin efectos secundarios.** Ejecutar `<cli> --version` (o `version`) con timeout corto, sin argumentos que inicien sesión ni tocar red.
3. **Estado de login sin leer credenciales.** Se usa el comando oficial del CLI si existe (`auth status` o similar) o se marca `UNKNOWN`. **Nunca** se abren ni copian archivos de credenciales: [PLAN §2.9](../../PLAN.md) lo prohíbe.
4. **Resultado.** Tabla con CLI, versión, ruta y estado (`READY`, `LOGIN_REQUIRED`, `NOT_FOUND`, `UNKNOWN`), guardada en `providers` como hoy.
5. **CLIs encontrados sin adapter.** Pasan a la fase de "adapter para CLI desconocido" (§3).

Riesgos:

- Ejecutar binarios desconocidos está fuera del escaneo: por eso solo se ejecutan nombres del catálogo, y los demás se listan por nombre sin ejecutar.
- El nombre de un binario puede coincidir con otra cosa. La identificación se confirma con la salida de `--help` o `--version` (texto que contenga el nombre del producto).

## 3. Adapter para un CLI sin soporte

Hay tres opciones, de menor a mayor costo y de menor a mayor riesgo.

### Opción A: adapter genérico declarativo (recomendada para el primer paso)

No se genera código. Se escribe **configuración** (TOML) que describe cómo correr el CLI:

```toml
[provider]
id = "aider"
command = "aider"
run_args = ["--message", "{prompt}", "--yes"]    # tarea no interactiva
cwd = "worktree"
output = "text"                                  # text | json-lines (solo si el CLI lo soporta)
quota_patterns = ["rate limit", "quota exceeded"]   # texto que indica cuota agotada
auth_patterns = ["not logged in", "API key"]        # texto que indica login requerido
```

Qué promete (nivel **básico**): correr tareas, detectar fallo por patrones de cuota o login, y cambiar de proveedor con handoff basado en el checkpoint de Symphony (no en el resume del CLI).

Qué no promete: eventos finos, resume nativo, conteo de tokens ni cuota exacta.

Ventajas: no ejecuta código generado, cabe en el invariante de "parsing determinista" (sin LLM en la ruta crítica) y se puede validar con fixtures.

### Opción B: adapter genérico con prueba automática

Igual que A, más una **prueba de capacidades** al agregar el CLI: correr una tarea trivial (por ejemplo, "responde ok") en un directorio vacío, capturar la salida y deducir el formato (texto, JSON por líneas) y si el CLI reporta un id de sesión.

- Gasta cuota del usuario. Debe pedir confirmación explícita, igual que las pruebas L3 de la regla "preguntar a Leo antes de gastar cuota".
- La deducción de formato es heurística. Debe guardar la salida como fixture y pedir confirmación antes de activar el adapter.

### Opción C: adapter completo generado automáticamente

Generar eventos, resume, handoff y cuota desde `--help` o la documentación es **poco confiable**. Razones:

- Los eventos canónicos (IDEA §5.3) requieren entender el formato de cada salida: qué es un turno, una herramienta, un error. El `--help` no lo describe.
- Resume y el id de sesión varían por CLI (en Kimi el id sale por stderr; en Copilot se puede fijar con `--session-id`).
- La taxonomía de errores (`QUOTA_EXHAUSTED` frente a `RATE_LIMITED`, [DB `provider_failures`](../spec/symphony_database.md)) se aprendió de fixtures reales, un 429 no es lo mismo que agotamiento.
- Validar requiere pruebas L3 con cuota real, que solo Leo autoriza.

**Conclusión:** el adapter completo **no** puede generarse con garantía de calidad en una sola pasada. Lo que sí se puede automatizar es un **borrador**: un generador (herramienta de desarrollo, no código de ejecución) que, a partir de fixtures reales, proponga el parser y las pruebas. Un humano lo revisa, corre L1 y L3, y solo entonces entra al repositorio. Esto se alinea con la regla de [CLAUDE.md](../../CLAUDE.md) de que los adapters se prueban con fixtures y L3 con permiso.

## 4. Riesgos transversales

- **Ejecución de código generado.** Un adapter generado que corre en la máquina del usuario es ejecución de código. Por eso la opción A usa configuración, no código. Si se usa C, el código debe pasar por revisión antes de instalarse, y un plugin de proveedor requiere un ADR (ADR-0015 lo tiene diferido).
- **Cuota del usuario.** Cualquier prueba que haga una tarea real consume cuota. Siempre con confirmación.
- **Credenciales.** El escaneo nunca lee archivos de login ni tokens.
- **ToS.** Correr un CLI oficial instalado localmente es el uso que [tos.md](tos.md) describe como el más seguro, pero la distribución a terceros sigue pendiente de revisión.
- **Invariantes del proyecto.** El núcleo no puede tener `if provider == ...`. La configuración declarativa cumple esto; el código generado tendría que pasar por la suite de contrato.

## 5. Decisiones propuestas

1. **Escaneo de CLIs conocidos:** sí, como `symphony providers scan`, solo con catálogo y sin ejecutar binarios desconocidos.
2. **CLIs desconocidos:** adapter **genérico declarativo** (opción A) como primer paso.
3. **Prueba de capacidades** (opción B): después, con confirmación explícita y guardando fixtures.
4. **Adapter completo** (opción C): no automático. Un generador que propone borradores a partir de fixtures, con revisión humana y pruebas L1 y L3. Fase posterior.
5. **Requiere ADR** antes de implementar: el formato de la configuración del adapter genérico y el escaneo de `PATH` (cambia lo que el daemon ejecuta al arrancar).

## 6. Pendientes

- ⛔ Leo: aprobar el ADR del adapter genérico declarativo y la política de no ejecutar binarios fuera del catálogo.
- ⛔ Leo: decidir si el escaneo corre al primer arranque o solo a petición.
- ⛔ Leo: confirmar que la prueba de capacidades (opción B) puede gastar una tarea trivial de cuota con confirmación del usuario.
- Verificar: qué CLIs del inventario soportan salida JSON por líneas y comando de estado de login.
