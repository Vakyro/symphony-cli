//! Adjuntos de un prompt (ADR-0026): imágenes y archivos que acompañan a un
//! `spawn`, un `send` o un turno del chat. Puro: el tipo se deduce de la extensión;
//! leer, hashear y guardar el archivo lo hace el daemon.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    /// pdf, docx, xlsx, csv, md…: se pasa nativo o se convierte a texto.
    Document,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Ruta absoluta en disco (la que ve el CLI del proveedor).
    pub path: PathBuf,
    pub mime: String,
    pub kind: AttachmentKind,
    /// BLAKE3 del contenido en el object store; lo llena el daemon al guardarlo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
}

impl Attachment {
    /// Adjunto con `mime` y `kind` deducidos de la extensión.
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let (mime, kind) = guess(&path);
        Self {
            path,
            mime: mime.to_string(),
            kind,
            blake3: None,
        }
    }
}

fn guess(path: &Path) -> (&'static str, AttachmentKind) {
    use AttachmentKind::{Document, Image, Other};
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "png" => ("image/png", Image),
        "jpg" | "jpeg" => ("image/jpeg", Image),
        "gif" => ("image/gif", Image),
        "webp" => ("image/webp", Image),
        "ico" => ("image/x-icon", Image),
        "svg" => ("image/svg+xml", Image),
        "pdf" => ("application/pdf", Document),
        "docx" => (
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Document,
        ),
        "xlsx" => (
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Document,
        ),
        "pptx" => (
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            Document,
        ),
        "csv" => ("text/csv", Document),
        "md" => ("text/markdown", Document),
        "txt" => ("text/plain", Document),
        "json" => ("application/json", Document),
        _ => ("application/octet-stream", Other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_and_mime_come_from_the_extension() {
        let a = Attachment::from_path("C:/x/Foto.PNG");
        assert_eq!(
            (a.mime.as_str(), a.kind),
            ("image/png", AttachmentKind::Image)
        );
        assert_eq!(
            Attachment::from_path("a.pdf").kind,
            AttachmentKind::Document
        );
        assert_eq!(Attachment::from_path("sin_ext").kind, AttachmentKind::Other);
    }

    #[test]
    fn roundtrips_as_json_without_hash() {
        let a = Attachment::from_path("/tmp/a.csv");
        let v = serde_json::to_value(&a).unwrap_or_default();
        assert_eq!(v["kind"], "document");
        assert!(v.get("blake3").is_none());
        assert_eq!(serde_json::from_value::<Attachment>(v).ok(), Some(a));
    }
}
