//! Ingesta, validación y extracción de texto de adjuntos (P22.A3, ADR-0026 §1).
//!
//! Cada adjunto recibido por IPC (`agent.create`, `agent.send`, `chat.send`) se valida en disco,
//! se normaliza a ruta absoluta, se guarda en el object store (BLAKE3 + zstd) para llenar
//! `Attachment.blake3` y, si es un documento soportado (`pdf`, `docx`, `xlsx`, `csv`) y existe
//! `pdftotext` o `pandoc` en el `PATH`, se extrae texto plano a `<archivo>.txt` junto al original.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use symphony_core::{AgentId, Attachment, RunId};
use symphony_object_store::ObjectStore;
use symphony_store::WriterHandle;
use symphony_store::attachments::MessageAttachment;

/// Extrae el parámetro opcional `attachments` de una petición IPC.
///
/// Acepta:
/// - ausente o `null` → lista vacía;
/// - array de rutas (`"foto.png"`) y/o objetos `Attachment` (`{"path": "...", ...}`).
pub fn parse_param(params: &Value) -> Result<Vec<PathBuf>, String> {
    match params.get("attachments") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let raw = match item {
                    Value::String(s) => Some(s.as_str()),
                    Value::Object(obj) => obj.get("path").and_then(Value::as_str),
                    _ => None,
                };
                match raw.map(str::trim).filter(|s| !s.is_empty()) {
                    Some(p) => out.push(PathBuf::from(p)),
                    None => {
                        return Err(
                            "cada elemento de `attachments` debe ser una ruta o un objeto Attachment con `path` no vacío"
                                .into(),
                        );
                    }
                }
            }
            Ok(out)
        }
        Some(_) => Err("`attachments` debe ser un array de rutas o adjuntos".into()),
    }
}

/// Quita el prefijo verbatim `\\?\` de `std::fs::canonicalize` en Windows para rutas de unidad
/// normales (`\\?\C:\...` → `C:\...`), manteniendo intactas las rutas UNC (`\\?\UNC\...`).
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str()
            && let Some(rest) = s.strip_prefix(r"\\?\")
            && !rest.starts_with(r"UNC\")
        {
            return PathBuf::from(rest);
        }
    }
    path
}

fn normalize_existing_file(raw: &Path, base_dir: Option<&Path>) -> Result<PathBuf, String> {
    let candidate = if raw.is_relative() {
        match base_dir {
            Some(base) => base.join(raw),
            None => raw.to_path_buf(),
        }
    } else {
        raw.to_path_buf()
    };
    let meta = std::fs::metadata(&candidate).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            format!("el archivo adjunto no existe: {}", raw.display())
        }
        _ => format!("no se puede leer el adjunto {}: {e}", raw.display()),
    })?;
    if !meta.is_file() {
        return Err(format!("el adjunto no es un archivo: {}", raw.display()));
    }
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|e| format!("no se pudo normalizar el adjunto {}: {e}", raw.display()))?;
    Ok(strip_verbatim_prefix(canonical))
}

fn sidecar_txt_path(original: &Path) -> PathBuf {
    let mut os: OsString = original.as_os_str().to_os_string();
    os.push(".txt");
    PathBuf::from(os)
}

fn temp_txt_path(dst: &Path) -> PathBuf {
    let mut os: OsString = dst.as_os_str().to_os_string();
    os.push(format!(".symphony-{}.tmp", std::process::id()));
    PathBuf::from(os)
}

/// Intenta extraer texto plano junto al original (`<archivo>.txt`) para documentos (`pdf`, `docx`,
/// `xlsx`, `csv`) usando `pdftotext` o `pandoc` si están disponibles. Si el binario no existe o
/// falla, devuelve `None` sin error para citar solo la ruta original (ADR-0026 §1).
pub fn extract_document_text(path: &Path) -> Option<PathBuf> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    match ext.as_str() {
        "pdf" => {
            let bin = symphony_adapter_common::find_on_path("pdftotext")?;
            extract_document_text_with(path, Some(&bin), None)
        }
        "docx" | "xlsx" | "csv" => {
            let bin = symphony_adapter_common::find_on_path("pandoc")?;
            extract_document_text_with(path, None, Some(&bin))
        }
        _ => None,
    }
}

/// Variante inyectable de [`extract_document_text`] para pruebas sin depender del `PATH`.
pub fn extract_document_text_with(
    path: &Path,
    pdftotext: Option<&Path>,
    pandoc: Option<&Path>,
) -> Option<PathBuf> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    let dst = sidecar_txt_path(path);
    let tmp = temp_txt_path(&dst);

    let ok = match ext.as_str() {
        "pdf" => {
            let bin = pdftotext?;
            Command::new(bin)
                .arg(path)
                .arg(&tmp)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }
        "docx" | "xlsx" | "csv" => {
            let bin = pandoc?;
            Command::new(bin)
                .arg(path)
                .args(["-t", "plain", "-o"])
                .arg(&tmp)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }
        _ => return None,
    };

    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    let non_empty = std::fs::metadata(&tmp).is_ok_and(|m| m.is_file() && m.len() > 0);
    if !non_empty {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    if std::fs::rename(&tmp, &dst).is_err() {
        // En Windows `rename` falla si `dst` ya existía: copiar y limpiar el temporal.
        if std::fs::copy(&tmp, &dst).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        let _ = std::fs::remove_file(&tmp);
    }
    Some(dst)
}

/// Valida cada ruta, la normaliza a absoluta, la guarda en el object store (BLAKE3) y extrae
/// texto plano junto al original cuando es un documento soportado con extractor en el `PATH`.
pub async fn ingest(
    paths: &[PathBuf],
    base_dir: Option<&Path>,
    writer: &WriterHandle,
    objects: &ObjectStore,
) -> Result<Vec<MessageAttachment>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let raw_paths = paths.to_vec();
    let base = base_dir.map(Path::to_path_buf);
    let obj_disk = objects.clone();

    // Lectura, compresión zstd al object store y extracción externa fuera del hilo de SQLite.
    let prepared: Vec<(MessageAttachment, Vec<u8>)> = tokio::task::spawn_blocking(move || {
        let mut out = Vec::with_capacity(raw_paths.len());
        for raw in &raw_paths {
            let abs = normalize_existing_file(raw, base.as_deref())?;
            let bytes = std::fs::read(&abs)
                .map_err(|e| format!("no se pudo leer el adjunto {}: {e}", abs.display()))?;
            let stored = obj_disk
                .write_object(&bytes)
                .map_err(|e| format!("no se pudo guardar el adjunto en el object store: {e}"))?;
            let mut attachment = Attachment::from_path(&abs);
            attachment.blake3 = Some(stored.hash);
            let text_path = extract_document_text(&abs);
            out.push((
                MessageAttachment {
                    attachment,
                    text_path,
                },
                bytes,
            ));
        }
        Ok::<_, String>(out)
    })
    .await
    .map_err(|e| format!("error interno preparando adjuntos: {e}"))??;

    let to_put: Vec<(Vec<u8>, String)> = prepared
        .iter()
        .map(|(m, bytes)| (bytes.clone(), m.attachment.mime.clone()))
        .collect();
    let obj_db = objects.clone();
    writer
        .write(Box::new(move |t| {
            for (bytes, mime) in &to_put {
                obj_db
                    .put(t, bytes, Some(mime.as_str()))
                    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            }
            Ok(())
        }))
        .await
        .map_err(|e| format!("no se pudieron registrar los adjuntos en la base: {e}"))?;

    Ok(prepared.into_iter().map(|(m, _)| m).collect())
}

/// Expande los adjuntos preparados a la lista que recibe el adapter: cada adjunto original más su
/// `.txt` extraído (si existe) para que `frame_attachments` cite ambos.
pub fn expand(items: &[MessageAttachment]) -> Vec<Attachment> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(item.attachment.clone());
        if let Some(txt) = &item.text_path {
            out.push(Attachment::from_path(txt.clone()));
        }
    }
    out
}

/// Persiste en `message_attachments` los adjuntos de un mensaje y suma su referencia en `blobs`.
pub async fn persist(
    writer: &WriterHandle,
    agent: AgentId,
    run: Option<RunId>,
    message_at: i64,
    items: &[MessageAttachment],
) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    let items = items.to_vec();
    writer
        .write(Box::new(move |t| {
            Ok(symphony_store::attachments::insert(
                t, agent, run, message_at, &items, message_at,
            )?)
        }))
        .await
        .map_err(|e| format!("no se pudieron guardar los adjuntos del mensaje: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_param_accepts_absent_strings_and_attachment_objects() {
        assert_eq!(parse_param(&json!({})).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(
            parse_param(&json!({ "attachments": null })).unwrap(),
            Vec::<PathBuf>::new()
        );
        let obj = serde_json::to_value(Attachment::from_path("/a/b.pdf")).unwrap();
        let parsed = parse_param(&json!({
            "attachments": ["/a/foto.png", obj]
        }))
        .unwrap();
        assert_eq!(
            parsed,
            vec![PathBuf::from("/a/foto.png"), PathBuf::from("/a/b.pdf")]
        );
    }

    #[test]
    fn parse_param_rejects_invalid_shapes_and_empty_paths() {
        assert!(parse_param(&json!({ "attachments": "foto.png" })).is_err());
        assert!(parse_param(&json!({ "attachments": [""] })).is_err());
        assert!(parse_param(&json!({ "attachments": [123] })).is_err());
        assert!(parse_param(&json!({ "attachments": [{ "mime": "image/png" }] })).is_err());
    }

    #[tokio::test]
    async fn ingest_validates_normalizes_and_stores_blake3_blob() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("foto.png");
        let data = b"\x89PNG\r\n\x1a\ncontenido-de-prueba";
        std::fs::write(&img, data).unwrap();
        let expected_hash = blake3::hash(data).to_hex().to_string();

        let db = dir.path().join("symphony.db");
        let writer = symphony_store::Writer::start(&db).unwrap();
        let objects = ObjectStore::new(dir.path().join("objects"));

        // Ruta relativa resuelta contra `base_dir`.
        let items = ingest(
            &[PathBuf::from("foto.png")],
            Some(dir.path()),
            &writer.handle(),
            &objects,
        )
        .await
        .unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].attachment.path.is_absolute());
        assert_eq!(items[0].attachment.mime, "image/png");
        assert_eq!(
            items[0].attachment.blake3.as_deref(),
            Some(expected_hash.as_str())
        );
        assert_eq!(objects.get(&expected_hash).unwrap(), data);

        // Archivo inexistente y carpeta fallan con errores claros.
        let missing = ingest(
            &[PathBuf::from("no-existe.png")],
            Some(dir.path()),
            &writer.handle(),
            &objects,
        )
        .await
        .unwrap_err();
        assert!(missing.contains("no existe"), "{missing}");

        let is_dir = ingest(
            &[dir.path().to_path_buf()],
            None,
            &writer.handle(),
            &objects,
        )
        .await
        .unwrap_err();
        assert!(is_dir.contains("no es un archivo"), "{is_dir}");

        writer.shutdown();
    }

    #[test]
    fn extract_document_text_writes_sidecar_txt_and_falls_back_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("informe.pdf");
        std::fs::write(&pdf, b"%PDF-1.4 fake").unwrap();

        // Sin extractor disponible → `None` y no deja `.txt`.
        assert_eq!(extract_document_text_with(&pdf, None, None), None);
        assert!(!dir.path().join("informe.pdf.txt").exists());

        // Extractor simulado con un script del SO que escribe el segundo argumento.
        #[cfg(windows)]
        let fake_bin = {
            let p = dir.path().join("fake-pdftotext.cmd");
            std::fs::write(&p, "@echo off\r\necho texto extraido > \"%~2\"\r\n").unwrap();
            p
        };
        #[cfg(not(windows))]
        let fake_bin = {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.path().join("fake-pdftotext.sh");
            std::fs::write(&p, "#!/bin/sh\necho 'texto extraido' > \"$2\"\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        let txt = extract_document_text_with(&pdf, Some(&fake_bin), None)
            .expect("debió crear el .txt junto al pdf");
        assert_eq!(txt, dir.path().join("informe.pdf.txt"));
        assert!(
            std::fs::read_to_string(&txt)
                .unwrap()
                .contains("texto extraido")
        );

        // `expand` incluye tanto el original como el `.txt` extraído.
        let mut att = Attachment::from_path(&pdf);
        att.blake3 = Some("abc".into());
        let expanded = expand(&[MessageAttachment {
            attachment: att,
            text_path: Some(txt.clone()),
        }]);
        assert_eq!(expanded.len(), 2);
        assert_eq!(expanded[0].path, pdf);
        assert_eq!(expanded[1].path, txt);
        assert_eq!(expanded[1].mime, "text/plain");
    }
}
