#!/usr/bin/env python3
"""Puente Symphony <-> Laya (ADR-0024).

Servidor HTTP de loopback que implementa el contrato de `crates/decision`
(POST {state, questions} -> [decisiones]) sobre el router de Laya. Es un proceso
aparte, instalado y administrado por el usuario: Symphony no lo arranca ni lo
distribuye. Solo usa la biblioteca estándar; `laya` se importa al arrancar.

    pip install laya
    python laya_bridge.py            # escucha en 127.0.0.1:8080/decision
"""

import argparse
import json
import math
import os
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PATH = "/decision"
MAX_BODY = 1 << 20  # Symphony también limita a 1 MiB


def to_laya(request):
    """Contrato de Symphony -> (state, preguntas de Laya). Lanza ValueError si es inválido."""
    state, questions = request.get("state"), request.get("questions")
    if not isinstance(state, str) or not isinstance(questions, list) or not questions:
        raise ValueError("se esperaba {state: str, questions: [..]}")
    out = {}
    for i, q in enumerate(questions):
        kind, prompt = q.get("type"), q.get("prompt")
        if not isinstance(prompt, str):
            raise ValueError(f"pregunta {i}: falta prompt")
        if kind == "choice":
            options = q.get("options")
            if not isinstance(options, list) or not options or not all(isinstance(o, str) for o in options):
                raise ValueError(f"pregunta {i}: options inválidas")
            if len(set(options)) != len(options):
                raise ValueError(f"pregunta {i}: opciones repetidas")
            out[f"q{i}"] = {"type": "choice", "instructions": prompt, "criteria": {o: o for o in options}}
        elif kind == "score":
            levels = q.get("levels")
            if not isinstance(levels, int) or isinstance(levels, bool) or not 2 <= levels <= 10:
                raise ValueError(f"pregunta {i}: levels fuera de 2..10")
            out[f"q{i}"] = {"type": "score", "instructions": prompt,
                            "criteria": [f"nivel {n}" for n in range(levels)]}
        elif kind == "noul":
            out[f"q{i}"] = {"type": "noul", "instructions": prompt}
        else:
            raise ValueError(f"pregunta {i}: tipo desconocido {kind!r}")
    return state, out


def _normalize(values):
    """Laya redondea a 4 decimales; Symphony exige suma 1 con error 1e-6."""
    if not values or any(not isinstance(v, (int, float)) or isinstance(v, bool)
                         or not math.isfinite(v) or v < 0 for v in values):
        raise ValueError("probabilidades inválidas")
    total = sum(values)
    if total <= 0:
        raise ValueError("probabilidades sin masa")
    return [v / total for v in values]


def _argmax(p):
    return max(range(len(p)), key=p.__getitem__)


def from_laya(request, answers):
    """Respuesta de Laya -> lista de decisiones de Symphony, en el orden de las preguntas."""
    out = []
    for i, q in enumerate(request["questions"]):
        a = answers[f"q{i}"]
        if q["type"] == "choice":
            p = _normalize([a["probabilities"][o] for o in q["options"]])
            out.append({"type": "choice", "index": _argmax(p), "probabilities": p})
        elif q["type"] == "score":
            # `score` de Laya es un valor esperado; la decisión discreta es el argmax.
            p = _normalize([a["probabilities"][str(n)] for n in range(q["levels"])])
            out.append({"type": "score", "level": _argmax(p), "probabilities": p})
        else:
            yes = a["noul"]
            p = _normalize([1.0 - yes, yes])
            out.append({"type": "noul", "value": p[1] >= 0.5, "probabilities": p})
    return out


MODEL = os.environ.get("LAYA_MODEL", "multilingual").strip() or "multilingual"


def decide(router, request, lock):
    state, questions = to_laya(request)
    with lock:  # un forward a la vez; el modelo no es reentrante
        # Un solo checkpoint fijo: con los tres cargados el puente ocupa ~5 GB de RAM.
        result = router.predict(state, questions, model=MODEL)
    return from_laya(request, result["answers"])


def make_handler(router):
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):  # silencio: el estado del proyecto no va a logs
            pass

        def _send(self, status, payload):
            body = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            self._send(200, {"ok": True}) if self.path == "/health" else self._send(404, {"error": "no existe"})

        def do_POST(self):
            if self.path != PATH:
                return self._send(404, {"error": "no existe"})
            try:
                length = int(self.headers.get("Content-Length", ""))
            except ValueError:
                return self._send(411, {"error": "falta Content-Length"})
            if not 0 < length <= MAX_BODY:
                return self._send(413, {"error": "cuerpo fuera de rango"})
            try:
                request = json.loads(self.rfile.read(length))
                self._send(200, decide(router, request, lock))
            except (ValueError, KeyError, TypeError, AttributeError) as e:
                self._send(422, {"error": str(e)})
            except Exception:  # noqa: BLE001 -- Symphony cae al router determinista
                self._send(500, {"error": "inferencia fallida"})

    return Handler


def create_server(router, port):
    return ThreadingHTTPServer(("127.0.0.1", port), make_handler(router))  # solo loopback


def load_router():
    from laya import Router  # import tardío: las pruebas no necesitan torch

    device = os.environ.get("LAYA_DEVICE", "").strip()
    router = Router(max_loaded=1, **({"device": device} if device else {}))
    router.preload([MODEL])
    return router


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--port", type=int, default=8080)
    port = ap.parse_args().port
    router = load_router()
    t0 = time.perf_counter()  # calentamiento: la primera inferencia es la lenta
    decide(router, {"state": "hola", "questions": [{"type": "noul", "prompt": "¿Es un saludo?"}]},
           threading.Lock())
    print(f"Laya listo (calentamiento {time.perf_counter() - t0:.2f} s). "
          f"Symphony: backend = \"http\", url = \"http://127.0.0.1:{port}{PATH}\"", flush=True)
    create_server(router, port).serve_forever()


if __name__ == "__main__":
    main()
