# Modelo de decisión local

Implementa ADR-0024 sin instalar ni iniciar el servidor. El backend está desactivado
por defecto. La configuración global admite:

```toml
[decision]
backend = "http"
url = "http://127.0.0.1:8080/decision"
timeout_ms = 1000
```

Los campos presentes de `.symphony/project.toml` sobrescriben los globales.
`Config::decision_for_project` resuelve y valida esa combinación; el archivo es
opcional. `HttpDecisionModel::from_config` devuelve `None` con backend `none`.

El adaptador envía POST JSON con `state` y `questions`. Cada pregunta lleva
`type` (`choice`, `score` o `noul`), `prompt` y, respectivamente, `options`,
`levels` o ningún campo adicional. La respuesta es un array JSON en el mismo
orden. Cada elemento lleva `type`, `probabilities` y `index`, `level` o `value`.
Índices y niveles comienzan en cero; Noul ordena las probabilidades como
`[false, true]`. Las distribuciones deben sumar 1 con tolerancia absoluta 1e-6.
La confianza procede de la alternativa elegida; un lote usa la menor confianza.

No hay un cliente HTTP en Cargo.lock. STACK reserva reqwest/rustls para el futuro
modo directo a proveedores. Se usa la alternativa autorizada con
`std::net::TcpStream`: HTTP/1.1 mínimo, Content-Length obligatorio, JSON sin
compresión ni chunked, cabeceras de hasta 16 KiB y cuerpo de hasta 1 MiB.
Solo acepta HTTP a IPs literales de loopback; no consulta DNS ni usa proxies o
redirecciones. El plazo único incluye conexión, escritura, lectura y validación.
Cada operación de socket recibe el tiempo restante, para que una respuesta lenta
no renueve el timeout.

El servidor debe implementar este contrato; Laya no lo habla de forma nativa.
El puente `examples/laya-bridge/` traduce entre ambos (proceso aparte, fuera del core). El llamador entrega el resultado a `cascade`: sin backend o
ante cualquier error devuelve Escalate. La integración con perfiles/router
corresponde a pasos posteriores de P19.
