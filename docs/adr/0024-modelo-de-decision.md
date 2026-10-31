# ADR-0024 · Modelo de decisión

- **Estado:** Aceptado por delegación de Leo según ROADMAP-2026-10-29 § P19.S1
- **Fecha:** 2026-10-31
- **Autor:** codex/gpt-6 · **Aprobado por:** Leo (delegación registrada en el roadmap y encargo de P19.S1)
- **Fase/paso:** P19.S1

## Contexto

PLAN § P19.S1 pide decisiones tipadas sin acoplar Symphony a Jev ni a un modelo concreto. [ROADMAP-2026-10-29 § P19.S1](../progress/ROADMAP-2026-10-29.md#s1--modelo-de-decisión-system-one) resuelve las decisiones que PLAN todavía marca pendientes: Laya, backend personalizable y umbrales 0.9/0.6. CONSTRAINTS A6/A7/A8 exige conservar el router determinista, la capacidad de desactivar lo inteligente y el core sin HTTP. Python no puede ser runtime de Symphony.

## Opciones consideradas

1. Integrar Laya y su runtime en Symphony: descartado por introducir Python/ML en el core.
2. Acoplarse a Jev o a un servicio remoto: descartado por limitar la personalización y permitir tráfico externo.
3. Contrato Rust independiente con adaptador HTTP de loopback y servidor local separado: elegido; permite Laya u otro backend compatible y mantiene el fallback determinista.

## Decisión

### Contrato y separación

Se crea `crates/decision` con el trait `DecisionModel`: **estado + preguntas tipadas → decisiones tipadas + probabilidades**, con errores explícitos. El estado describe la situación a clasificar; las preguntas y respuestas conservan su correspondencia. Las primitivas son:

| Pregunta | Decisión | Límites |
|---|---|---|
| `Choice` | Opción elegida y probabilidades de las opciones | De 1 a 255 opciones; índice válido |
| `Score` | Nivel elegido y probabilidades de los niveles | De 2 a 10 niveles; nivel válido |
| `Noul` | Sí/no y probabilidades de ambos resultados | Dos resultados booleanos |

Los tipos y la validación rechazan preguntas fuera de límites, respuestas de otro tipo, resultados sin correspondencia y probabilidades no finitas o fuera de [0, 1]. Las distribuciones deben ser coherentes con las alternativas y sumar 1 con tolerancia numérica documentada. La confianza es la probabilidad de la decisión elegida, no una puntuación libre adicional del servidor.

La cascada es una función pura, sin I/O, independiente del trait y del transporte. Recibe un resultado validado o la ausencia/error del backend y devuelve `Act`, `Confirm` o `Escalate`. El adaptador HTTP vive separado de esa función en el mismo crate; `crates/core` solo contiene configuración y validación, sin cliente HTTP. No se modifica la lógica del router existente.

### Configuración y despliegue

La sección `[decision]` en `~/.symphony/config.toml` admite `backend = "none" | "http"`, `url` y `timeout_ms`. Los campos presentes en `.symphony/project.toml` sobrescriben los globales; los ausentes heredan. El archivo de proyecto es opcional. Sin configuración se usa `backend = "none"`: no se inicia ningún proceso ni se realiza ninguna petición.

Laya es el backend recomendado cuando el usuario activa HTTP. Corre como proceso local aparte, instalado y administrado por el usuario; Symphony no distribuye, instala ni arranca Python, pesos ni servidores. Otro backend puede implementar el mismo contrato, directamente o mediante un adaptador externo. Este ADR no presupone compatibilidad nativa entre el JSON de Symphony y la API de Laya.

HTTP admite únicamente direcciones IP literales de loopback (`127.0.0.0/8` o `::1`), sin credenciales, proxies ni redirecciones. Se rechazan nombres DNS y destinos externos para no abrir vías de salida fuera de loopback. El timeout debe ser positivo y acotar toda la petición. Los errores de transporte, HTTP, timeout o validación de la respuesta activan el fallback. La dependencia HTTP se elegirá entre las ya presentes en el workspace o STACK §58, tras revisar `Cargo.toml`; no se añade al core. No hay telemetría ni llamadas a proveedores reales.

### Cascada y fallback

| Condición | Resultado | Comportamiento |
|---|---|---|
| Confianza > 0.9 | `Act` | Permite actuar con la decisión tipada |
| 0.6 ≤ confianza ≤ 0.9 | `Confirm` | Solicita confirmación humana antes de actuar |
| Confianza < 0.6 | `Escalate` | Delega al LLM/router determinista según el llamador |
| Sin backend o error/timeout/respuesta inválida | `Escalate` | Usa el router determinista existente |

Los valores exactos 0.6 y 0.9 solicitan confirmación. `Escalate` no invoca por sí mismo un LLM ni introduce red en la función pura. En ausencia o fallo del backend se conserva siempre el comportamiento determinista anterior. La integración posterior decide cuándo consultar el modelo, fuera del camino crítico por evento; las decisiones no eluden permisos ni validaciones del sistema.

## Evidencia

La elección y los umbrales proceden de las decisiones de Leo en el roadmap § P19.S1 y del encargo explícito de este paso. PLAN § P19.S1 contiene la investigación previa de alternativas. No se ha instalado ni ejecutado Laya, ni medido aquí su latencia, calibración o consumo: no se presentan esos objetivos como resultados comprobados.

## Consecuencias

- P19.S1 implementará tipos, trait, cascada pura, adaptador HTTP local y configuración opcional en core. Probará los bordes 0.6/0.9 y el fallback por fallo del backend.
- P19.S2–S5 podrán consumir el contrato para perfiles, planeador y delegación; esa integración queda fuera de este paso.
- Se mantiene A6: el router sigue siendo determinista y disponible. La excepción acotada a A8 permite solo HTTP de loopback en el adaptador opcional, nunca en `crates/core` ni hacia servicios externos.
- La instalación normal continúa funcionando sin Laya, Python ni configuración por proyecto. Activar un servidor es una elección del usuario.
- La compatibilidad real con un servidor Laya y sus métricas requieren validación posterior; esta decisión no afirma haberla probado.
