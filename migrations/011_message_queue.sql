-- P25: cola de mensajes para un agente ocupado cuyo CLI no escucha a mitad de turno.
--
-- La cola de trabajo vive en memoria; esta tabla la respalda para que un cierre del daemon no
-- pierda lo que el usuario ya mandó. La fila se borra cuando el turno que la lleva ya abrió.
-- El orden es el de inserción (`rowid`). Cada adjunto sostiene una referencia en `blobs`.
CREATE TABLE queued_messages (
    id               TEXT PRIMARY KEY,
    agent_id         TEXT NOT NULL REFERENCES agents(id),
    text             TEXT NOT NULL,
    attachments_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(attachments_json)),
    created_at       INTEGER NOT NULL
) STRICT;
CREATE INDEX queued_messages_agent ON queued_messages(agent_id);
