# ADR-0025 · Autoarranque del servidor de decisión

- **Estado:** Aceptado (encargo explícito de Leo, 2026-11-09: «que Laya se inicie al iniciar Symphony»)
- **Fecha:** 2026-11-09
- **Autor:** claude-code · **Aprobado por:** Leo
- **Fase/paso:** P19.S1 (enmienda de ADR-0024), usada por P19.S4–S5
- **Enmienda:** ADR-0024 decía «Symphony no distribuye, instala ni arranca Python, pesos ni
  servidores». Se mantiene lo de **distribuir e instalar**; se levanta lo de **arrancar**, y solo
  si el usuario lo pide.

## Contexto

ADR-0024 dejó el servidor de decisión (Laya) como un proceso aparte que el usuario arranca a
mano. En la práctica significa que `@automatic`, la delegación por tarea (P19.S4) y `/orchester`
(P19.S5) caen siempre al clasificador determinista salvo que el usuario se acuerde de lanzar el
puente antes. Leo pidió que arranque solo con Symphony.

## Opciones consideradas

1. Dejarlo manual: descartado, es justo lo que pidió quitar.
2. Servicio del sistema (Task Scheduler, systemd, launchd): descartado; es instalación fuera del
   proyecto, distinta por sistema y difícil de apagar.
3. El daemon lo lanza como proceso hijo cuando `[decision] autostart = true`: elegido.

## Decisión

- `[decision]` gana dos campos: `autostart` (bool, **apagado por defecto**) y `python` (ruta; vacío =
  `~/.symphony/laya-venv/{Scripts/python.exe | bin/python}`).
- `symphonyd` llama a `bridge::start` al arrancar. Solo actúa con `backend = "http"` y
  `autostart = true`. Si el puerto de `url` ya responde (otro daemon, o el usuario lo lanzó a
  mano) **no** lanza otro. Si falta Python o `laya`, lo dice en el log y todo cae al router
  determinista (ADR-0024).
- El script del puente (`examples/laya-bridge/laya_bridge.py`) va **dentro del binario** con
  `include_str!` y se escribe en `~/.symphony/laya/`. `cargo install` no copia `examples/`.
- El proceso hijo muere con el daemon (`Drop` → `kill`). Su salida va a
  `~/.symphony/logs/laya-bridge.log`. En Windows se lanza sin ventana.
- El puente carga **un solo checkpoint** (`multilingual`, `LAYA_MODEL` lo cambia) con
  `max_loaded=1`: con los tres cargados ocupaba ~4.9 GB de RAM.
- El core sigue sin depender de Python: es un proceso opcional que instala el usuario
  (`pip install laya` en su venv). Sigue en vigor «solo loopback» (ADR-0024).

## Consecuencias

- Con varios proyectos hay un daemon por proyecto (ADR-0018): el primero que arranca lanza el
  puente y los demás lo reutilizan. Si ese daemon se apaga, el puente muere con él y los otros
  caen al determinista hasta que alguno vuelva a arrancar. Aceptado; la alternativa (puente que
  sobrevive a los daemons) deja procesos de 1.7 GB huérfanos.
- Dos daemons que arranquen a la vez pueden lanzar dos puentes; el segundo falla al enlazar el
  puerto y sale. Aceptado: un candado entre procesos no vale la complejidad.
- La primera carga descarga los pesos (~1.5 GB por checkpoint) y tarda minutos; mientras tanto las
  decisiones caen al determinista, sin bloquear el arranque.
- `include_str!` con ruta relativa al repo impide publicar `symphony-daemon` en crates.io sin mover
  el script dentro del crate. No hay planes de publicarlo.
