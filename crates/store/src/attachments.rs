//! Adjuntos de los mensajes del usuario (P22.A3, ADR-0026 §1, migración 010).
//!
//! Un mensaje se identifica por `(agent_id, message_at)`: el recorder guarda el mensaje del
//! usuario con `created_at` = instante del evento, y el daemon registra aquí sus adjuntos con ese
//! mismo instante. Cada fila suma una referencia al blob para que el GC no borre el contenido.

use std::path::PathBuf;

use rusqlite::{Connection, params};
use symphony_core::{AgentId, Attachment, AttachmentKind, RunId};

use crate::repo::RepoError;

/// Un adjunto ya guardado en el object store (con `blake3`), y el `.txt` extraído si lo hubo.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MessageAttachment {
    pub attachment: Attachment,
    pub text_path: Option<PathBuf>,
}

fn kind_str(k: AttachmentKind) -> &'static str {
    match k {
        AttachmentKind::Image => "image",
        AttachmentKind::Document => "document",
        AttachmentKind::Other => "other",
    }
}

fn kind_from(s: &str) -> AttachmentKind {
    match s {
        "image" => AttachmentKind::Image,
        "document" => AttachmentKind::Document,
        _ => AttachmentKind::Other,
    }
}

/// Registra los adjuntos de un mensaje. Cada blob ya tiene que estar en `blobs`
/// (`ObjectStore::put`); un adjunto sin `blake3` es un error del llamador.
pub fn insert(
    conn: &Connection,
    agent: AgentId,
    run: Option<RunId>,
    message_at: i64,
    items: &[MessageAttachment],
    now: i64,
) -> Result<(), RepoError> {
    for (seq, item) in items.iter().enumerate() {
        let a = &item.attachment;
        let Some(hash) = a.blake3.as_deref() else {
            return Err(RepoError::Invalid(format!(
                "el adjunto {} no está en el object store",
                a.path.display()
            )));
        };
        let refs = conn.execute(
            "UPDATE blobs SET ref_count = ref_count + 1 WHERE hash = ?1",
            [hash],
        )?;
        if refs == 0 {
            return Err(RepoError::NotFound {
                entity: "blob",
                id: hash.to_string(),
            });
        }
        conn.execute(
            "INSERT INTO message_attachments
                 (agent_id, run_id, message_at, seq, path, mime, kind, blob_hash, text_path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                agent.to_string(),
                run.map(|r| r.to_string()),
                message_at,
                seq as i64,
                a.path.to_string_lossy(),
                a.mime,
                kind_str(a.kind),
                hash,
                item.text_path.as_ref().map(|p| p.to_string_lossy()),
                now
            ],
        )?;
    }
    Ok(())
}

/// Los adjuntos de un agente, agrupados por el instante del mensaje (en orden).
pub fn for_agent(
    conn: &Connection,
    agent: AgentId,
) -> Result<Vec<(i64, MessageAttachment)>, RepoError> {
    let mut stmt = conn.prepare(
        "SELECT message_at, path, mime, kind, blob_hash, text_path FROM message_attachments
         WHERE agent_id = ?1 ORDER BY message_at, seq",
    )?;
    let rows = stmt.query_map([agent.to_string()], |r| {
        let (path, kind): (String, String) = (r.get(1)?, r.get(3)?);
        let text: Option<String> = r.get(5)?;
        Ok((
            r.get::<_, i64>(0)?,
            MessageAttachment {
                attachment: Attachment {
                    path: PathBuf::from(path),
                    mime: r.get(2)?,
                    kind: kind_from(&kind),
                    blake3: Some(r.get(4)?),
                },
                text_path: text.map(PathBuf::from),
            },
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}
