-- 009 · Perfiles de orquestación automática (P19.S2, ADR-0024).
-- Cinco profiles más sobre el sistema existente: misma tabla, mismos pesos y mismos
-- profile_models que siembra el daemon al arrancar (routing::bootstrap), editables como
-- los demás. Los pesos parten de los profiles que ya representan cada objetivo.
-- `@automatic` se resuelve siempre a un profile concreto según la tarea con el
-- clasificador determinista del router (symphony_router::automatic_profile), así que sus
-- pesos solo son un respaldo.

INSERT OR IGNORE INTO profiles (id, description, weights_json, builtin) VALUES
    ('@best-coding',    'Best available for coding',              '{"fit":1.0,"context":0.3,"health":0.5,"quota":0.4,"scarcity":0.4,"failures":0.5,"load":0.2,"speed":0.1}', 1),
    ('@best-reasoning', 'Best available for difficult reasoning', '{"fit":1.2,"context":0.4,"health":0.4,"quota":0.2,"scarcity":0.2,"failures":0.4,"load":0.1,"speed":0.0}', 1),
    ('@fastest',        'Fastest available response',             '{"fit":0.4,"context":0.1,"health":0.5,"quota":0.3,"scarcity":0.2,"failures":0.4,"load":0.3,"speed":1.0}', 1),
    ('@cheap',          'Cheapest available model',               '{"fit":0.5,"context":0.2,"health":0.5,"quota":1.0,"scarcity":1.0,"failures":0.5,"load":0.3,"speed":0.2}', 1),
    ('@automatic',      'Router picks the profile from the task', '{"fit":1.0,"context":0.3,"health":0.5,"quota":0.4,"scarcity":0.4,"failures":0.5,"load":0.2,"speed":0.1}', 1);
