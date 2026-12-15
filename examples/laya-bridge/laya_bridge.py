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
import queue
import subprocess
import sys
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


def serve_worker():
    """Proceso que carga el modelo: una petición JSON por línea de stdin, una respuesta por línea."""
    out, sys.stdout = sys.stdout, sys.stderr  # laya imprime avisos: no ensucian el protocolo
    router = load_router()
    print(json.dumps({"ready": True}), file=out, flush=True)
    for line in sys.stdin:  # stdin cerrado = el puente murió: el modelo se va con él
        try:
            req = json.loads(line)
            reply = {"result": router.predict(req["state"], req["questions"], model=MODEL)}
        except Exception as e:  # noqa: BLE001
            reply = {"error": str(e)}
        print(json.dumps(reply, default=float), file=out, flush=True)


class Worker:
    """El modelo (~1,6 GB) vive en un subproceso que se lanza al primer uso y se mata tras
    `idle` segundos sin peticiones: en reposo el puente ocupa unos 15 MB."""

    def __init__(self, idle=300.0, load_timeout=90.0, command=None, offline=True):
        self.idle, self.load_timeout, self.offline = idle, load_timeout, offline
        self.command = command or [sys.executable, os.path.abspath(__file__), "--worker"]
        self.lock = threading.Lock()
        self.proc, self.lines, self.last = None, None, 0.0

    def _spawn(self):
        env = dict(os.environ)
        if self.offline:  # sin consultar a HuggingFace en cada arranque (tardaba minutos)
            env.setdefault("HF_HUB_OFFLINE", "1")
        flags = 0x08000000 if os.name == "nt" else 0  # CREATE_NO_WINDOW
        self.proc = subprocess.Popen(self.command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     env=env, encoding="utf-8", creationflags=flags)
        self.lines = queue.Queue()

        def read(proc, lines):
            for line in proc.stdout:
                lines.put(line)
            lines.put(None)

        threading.Thread(target=read, args=(self.proc, self.lines), daemon=True).start()

    def _next(self):
        line = self.lines.get(timeout=self.load_timeout)
        if line is None:
            raise RuntimeError("el proceso del modelo terminó")
        return json.loads(line)

    def stop(self):
        if self.proc:
            self.proc.kill()
            self.proc.wait()
            self.proc = None

    def predict(self, state, questions, model=None):
        with self.lock:
            try:
                if not self.proc or self.proc.poll() is not None:
                    self._spawn()
                    try:
                        self._next()
                    except RuntimeError:
                        if not self.offline:
                            raise
                        self.offline = False  # aún no está descargado: se baja una vez
                        self._spawn()
                        self._next()
                self.proc.stdin.write(json.dumps({"state": state, "questions": questions}) + "\n")
                self.proc.stdin.flush()
                reply = self._next()
            except Exception:
                self.stop()
                raise
            self.last = time.monotonic()
        if "error" in reply:
            raise RuntimeError(reply["error"])
        return reply["result"]

    def reap(self):
        """Mata el modelo si lleva `idle` segundos sin usarse."""
        with self.lock:
            if self.proc and time.monotonic() - self.last >= self.idle:
                self.stop()


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--port", type=int, default=8080)
    ap.add_argument("--worker", action="store_true", help="uso interno: el proceso del modelo")
    args = ap.parse_args()
    if args.worker:
        return serve_worker()
    worker = Worker(idle=float(os.environ.get("LAYA_IDLE_SECS", "300")))
    server = create_server(worker, args.port)  # primero el puerto: si está ocupado, falla ya

    def reaper():
        while True:
            time.sleep(15)
            worker.reap()

    threading.Thread(target=reaper, daemon=True).start()
    print(f"Puente de Laya listo (el modelo se carga al primer uso). "
          f"Symphony: backend = \"http\", url = \"http://127.0.0.1:{args.port}{PATH}\"", flush=True)
    try:
        server.serve_forever()
    finally:
        worker.stop()


if __name__ == "__main__":
    main()
