"""Prueba del puente con un router falso (sin torch): python -m unittest examples/laya-bridge/test_laya_bridge.py"""
import http.client
import json
import sys
import threading
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import laya_bridge as lb  # noqa: E402


class FakeRouter:
    """Responde con la forma de Laya, con probabilidades redondeadas a 4 decimales."""

    def predict(self, state, questions, model=None):
        answers = {}
        for qid, q in questions.items():
            if q["type"] == "choice":
                keys = list(q["criteria"])
                p = [0.7] + [0.3 / (len(keys) - 1)] * (len(keys) - 1) if len(keys) > 1 else [1.0]
                answers[qid] = {"type": "choice", "choice": keys[0],
                                "probabilities": {k: round(v, 4) for k, v in zip(keys, p)}}
            elif q["type"] == "score":
                n = len(q["criteria"])
                p = [0.1] * (n - 1) + [1 - 0.1 * (n - 1)]
                answers[qid] = {"type": "score", "score": 1.7,  # esperado, no el argmax
                                "probabilities": {str(i): round(v, 4) for i, v in enumerate(p)}}
            else:
                answers[qid] = {"type": "noul", "noul": 0.8123}
        return {"answers": answers}


REQUEST = {"state": "tarea", "questions": [
    {"type": "choice", "prompt": "perfil", "options": ["@code", "@fast", "@docs"]},
    {"type": "score", "prompt": "dificultad", "levels": 4},
    {"type": "noul", "prompt": "¿razonamiento?"},
]}


class BridgeTest(unittest.TestCase):
    def test_conversion_cumple_el_contrato_de_symphony(self):
        out = lb.decide(FakeRouter(), REQUEST, threading.Lock())
        self.assertEqual([d["type"] for d in out], ["choice", "score", "noul"])
        for d in out:  # la validación de Rust: suma 1 ± 1e-6, cada p en [0, 1]
            self.assertAlmostEqual(sum(d["probabilities"]), 1.0, delta=1e-9)
            self.assertTrue(all(0 <= v <= 1 for v in d["probabilities"]))
        self.assertEqual(out[0]["index"], 0)
        self.assertEqual(out[1]["level"], 3)  # argmax de las probabilidades, no el score esperado
        self.assertTrue(out[2]["value"])
        self.assertEqual(set(out[2]), {"type", "value", "probabilities"})  # deny_unknown_fields

    def test_rechaza_entradas_invalidas(self):
        for bad in ({"state": "x", "questions": []},
                    {"state": "x", "questions": [{"type": "score", "prompt": "p", "levels": 1}]},
                    {"state": "x", "questions": [{"type": "choice", "prompt": "p", "options": ["a", "a"]}]}):
            with self.assertRaises(ValueError):
                lb.to_laya(bad)

    def test_servidor_http_en_loopback(self):
        server = lb.create_server(FakeRouter(), 0)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)
        c = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=5)
        c.request("POST", lb.PATH, json.dumps(REQUEST), {"Content-Type": "application/json"})
        r = c.getresponse()
        self.assertEqual(r.status, 200)
        self.assertIsNotNone(r.getheader("Content-Length"))  # Symphony lo exige
        self.assertEqual(len(json.loads(r.read())), 3)
        c = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=5)
        c.request("POST", lb.PATH, json.dumps({"state": "x", "questions": []}))
        self.assertEqual(c.getresponse().status, 422)


    def test_el_modelo_se_carga_al_usarse_y_se_descarga_en_reposo(self):
        fake = ("import sys,json\n"
                "print(json.dumps({'ready': 1}), flush=True)\n"
                "for l in sys.stdin: print(json.dumps({'result': {'answers': {}}}), flush=True)")
        worker = lb.Worker(idle=0, command=[sys.executable, "-c", fake])
        self.assertIsNone(worker.proc)
        self.assertEqual(worker.predict("s", {}), {"answers": {}})
        self.assertIsNotNone(worker.proc)
        worker.reap()
        self.assertIsNone(worker.proc)
        self.assertEqual(worker.predict("s", {}), {"answers": {}})
        worker.stop()

if __name__ == "__main__":
    unittest.main()
