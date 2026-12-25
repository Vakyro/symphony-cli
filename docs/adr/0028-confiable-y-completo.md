# ADR-0028 · Confiable y completo (P24)

- **Estado:** Aceptado por delegación de Leo (2026-12-24: «empieza para terminar todos»)
- **Fecha:** 2026-12-24 · **Autor:** claude-code

## 1. Una carpeta de caché de Cargo tiene un solo dueño

Cargo no distingue dos worktrees del mismo repo. Con el `build-dir` compartido daba por fresco lo
compilado con el código de otro y un agente probaba un binario ajeno. Ahora cada carpeta tiene un
dueño a la vez. Al cambiar de dueño se conservan las dependencias y se borran las huellas de los
crates del proyecto. Hay tantas carpetas como agentes simultáneos.

## 2. La cuota agotada se anota por cuenta, no por proveedor

OpenCode reúne cuentas distintas (Zen gratis, Go, Copilot…) y Antigravity separa Gemini de
Claude/GPT. Agotar una deja las demás utilizables. Los otros proveedores siguen con una sola.

## 3. La cola cubre a los CLIs sin harness ni hooks

Antigravity y Junie usan sus propias herramientas. En su `PATH` va primero una carpeta con
envoltorios (`cargo`, `npm`, `pytest`…), que son el mismo binario de Symphony enlazado con otro
nombre: piden turno y corren el programa real con sus argumentos, su terminal y su código de
salida. Nunca se niegan: tras 10 minutos corren igual.

Un agente nuevo espera en `WAITING_RESOURCE` si la RAM pasa el techo del perfil y ya hay otro
trabajando.

## 4. Vista previa y conversaciones sueltas (cambia ADR-0026 §2)

- **`symphony talk <nombre>`** abre el chat de siempre en `~/.symphony/talk/<nombre>`, un repo
  propio, en vez de tablas y una pestaña nuevas. Da lo pedido (conversar sin tocar un proyecto, con
  cualquier modelo, y retomar por nombre) sin una segunda implementación del chat.
- **Imágenes con medios bloques** en vez de `ratatui-image`: se ven en cualquier terminal con color
  y no dependen de sixel ni kitty. Dependencia nueva: `image` (solo decodificadores comunes).
- PDF y Office usan `pdftotext` y `pandoc` si están instalados.

## 5. El daemon se apaga sin uso

Sin clientes, agentes ni mensajes en cola durante 10 minutos, termina. El siguiente `symphony` lo
arranca.

## Medición

Seis agentes reales (Antigravity, Gemini 4 Neon Low), proyecto Rust pequeño, 16 GB de RAM, perfil
PERFORMANCE. Una corrida de cada una:

| | Sin envoltorios | Con envoltorios |
|---|---|---|
| Pico de RAM de todo el árbol | 4.7 GB | 3.5 GB |
| Compiladores a la vez | 14 | 7 |
| RAM libre mínima | 5.4 GB | 6.2 GB |
| Tiempo total | 202 s | 200 s |
| Agentes con trabajo entregado | 6 de 6 | 6 de 6 |

Con 2 agentes el pico fue de 1.6 GB y con 4, de 3.1 GB (ambos sin envoltorios).
