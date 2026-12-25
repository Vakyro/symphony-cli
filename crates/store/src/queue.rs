//! Respaldo en disco de los mensajes en cola (P25, migración 011).

use rusqlite::{Connection, params};
use symphony_core::AgentId;

use crate::attachments::MessageAttachment;
use crate::repo::RepoError;

/// Un mensaje que espera el siguiente turno de su agente.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedMessage {
    pub id: String,
    pub text: String,
    pub attachments: Vec<MessageAttachment>,
}

fn shift_refs(conn: &Connection, items: &[MessageAttachment], delta: i64) -> Result<(), RepoError> {
    for hash in items.iter().filter_map(|i| i.attachment.blake3.as_deref()) {
        conn.execute(
            "UPDATE blobs SET ref_count = MAX(ref_count + ?2, 0) WHERE hash = ?1",
            params![hash, delta],
        )?;
    }
    Ok(())
}

fn json_err(e: serde_json::Error) -> RepoError {
    RepoError::Invalid(format!("adjuntos de un mensaje en cola: {e}"))
}

/// Guarda un mensaje al final de la cola de `agent`.
pub fn push(
    conn: &Connection,
    agent: AgentId,
    msg: &QueuedMessage,
    now: i64,
) -> Result<(), RepoError> {
    let attachments = serde_json::to_string(&msg.attachments).map_err(json_err)?;
    conn.execute(
        "INSERT INTO queued_messages (id, agent_id, text, attachments_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![msg.id, agent.to_string(), msg.text, attachments, now],
    )?;
    shift_refs(conn, &msg.attachments, 1)
}

/// Quita de la cola los mensajes ya entregados. Uno que ya no está no es un error.
pub fn remove(conn: &Connection, messages: &[QueuedMessage]) -> Result<(), RepoError> {
    for m in messages {
        if conn.execute("DELETE FROM queued_messages WHERE id = ?1", [&m.id])? > 0 {
            shift_refs(conn, &m.attachments, -1)?;
        }
    }
    Ok(())
}

/// Todo lo que está en cola de agentes sin archivar, en el orden en que se mandó.
pub fn all(conn: &Connection) -> Result<Vec<(AgentId, QueuedMessage)>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT q.agent_id, q.id, q.text, q.attachments_json
         FROM queued_messages q JOIN agents a ON a.id = q.agent_id
         WHERE a.archived_at IS NULL ORDER BY q.rowid",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(agent, id, text, attachments)| {
            let agent = agent
                .parse()
                .map_err(|e| RepoError::Invalid(format!("agente de un mensaje en cola: {e}")))?;
            let attachments = serde_json::from_str(&attachments).map_err(json_err)?;
            Ok((
                agent,
                QueuedMessage {
                    id,
                    text,
                    attachments,
                },
            ))
        })
        .collect()
}
