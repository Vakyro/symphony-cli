# Puente Symphony ↔ Laya

Implementa el backend `[decision]` de [ADR-0024](../../docs/adr/0024-modelo-de-decision.md) con
[Laya](https://huggingface.co/convaiinnovations/laya) (Apache-2.0). Proceso aparte e instalado por el
usuario: el core de Symphony no depende de Python.

```bash
python -m venv ~/.symphony/laya-venv
~/.symphony/laya-venv/Scripts/python -m pip install laya      # Linux/macOS: bin/python
~/.symphony/laya-venv/Scripts/python examples/laya-bridge/laya_bridge.py
```

La primera vez descarga los pesos (~1.5 GB). Al arrancar precarga y calienta **un** checkpoint
(`multilingual`; `LAYA_MODEL=english` lo cambia: cargar los tres ocupa ~5 GB de RAM) y solo
escucha en `127.0.0.1:8080/decision` (`--port` cambia el puerto; `LAYA_DEVICE=cpu|cuda|mps` fija
el dispositivo).

**Arranque automático** ([ADR-0025](../../docs/adr/0025-autoarranque-del-servidor-de-decision.md)):
con `autostart = true` en `[decision]`, `symphonyd` lanza este mismo script (va dentro del binario)
al iniciar y lo detiene al apagarse; si el puerto ya responde no lanza otro. Usa el Python de
`~/.symphony/laya-venv` o el de `python = "..."`. Registro: `~/.symphony/logs/laya-bridge.log`.

`~/.symphony/config.toml` (o `.symphony/project.toml` por proyecto):

```toml
[decision]
backend = "http"
url = "http://127.0.0.1:8080/decision"
timeout_ms = 3000   # en CPU una inferencia tarda más que los 1000 ms por defecto
autostart = true    # opcional: que Symphony lo arranque solo
```

Si el puente no corre, falla o tarda más que `timeout_ms`, Symphony cae al router determinista.

## Qué traduce

| Symphony | Laya |
|---|---|
| `choice` + `options` | `choice` con `criteria` = opciones; `index` = posición de la opción elegida |
| `score` + `levels` | `score` con niveles `nivel 0..N-1`; `level` = argmax de `probabilities` (el `score` de Laya es un valor esperado) |
| `noul` | `noul` = P(sí); `probabilities` = `[1-p, p]` |

Laya redondea a 4 decimales; el puente renormaliza para cumplir la suma 1 ± 1e-6 que valida Symphony.

Prueba (sin torch): `python examples/laya-bridge/test_laya_bridge.py`.
