-- P22.A3 (ADR-0026 §1): adjuntos de los mensajes del usuario.
--
-- `messages` no tiene columna de metadatos, así que los adjuntos van aparte. Un mensaje se
-- identifica por (agent_id, message_at): el recorder guarda el mensaje del usuario con
-- `created_at = occurred_at` del evento, y aquí se usa el mismo instante.
-- `blob_hash` sostiene una referencia en `blobs` para que el GC del object store no borre el
-- contenido mientras el adjunto exista.
CREATE TABLE message_attachments (
    agent_id    TEXT NOT NULL REFERENCES agents(id),
    run_id      TEXT REFERENCES agent_runs(id),
    message_at  INTEGER NOT NULL,
    seq         INTEGER NOT NULL,
    path        TEXT NOT NULL,
    mime        TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('image','document','other')),
    blob_hash   TEXT NOT NULL REFERENCES blobs(hash),
    -- Texto extraído con pdftotext/pandoc junto al original, si se pudo.
    text_path   TEXT,
    created_at  INTEGER NOT NULL,
    PRIMARY KEY (agent_id, message_at, seq)
) STRICT;
CREATE INDEX message_attachments_blob ON message_attachments(blob_hash);
