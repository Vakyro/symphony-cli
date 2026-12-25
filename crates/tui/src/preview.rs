//! Vista previa de archivos dentro de la terminal (ADR-0028 §4): imágenes con medios bloques
//! (`▀`, dos píxeles por celda; sirve en cualquier terminal con color), Markdown, texto, PDF y
//! documentos de Office. Lo que no se puede mostrar se abre con el programa del sistema.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use image::{DynamicImage, GenericImageView, Rgba, imageops::FilterType};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::theme::Theme;

/// Lo más que se lee de un archivo de texto.
const MAX_TEXT: usize = 512 * 1024;
/// Una imagen más grande en disco no se decodifica.
const MAX_IMAGE: u64 = 40 * 1024 * 1024;
/// Las imágenes se guardan ya reducidas: ninguna terminal tiene más columnas que esto.
const MAX_SIDE: u32 = 400;

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    Image(DynamicImage),
    Markdown(String),
    Text(String),
    /// Por qué no hay vista previa.
    None(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub path: PathBuf,
    pub body: Body,
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

pub fn is_image(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico"
    )
}

/// ¿Es un archivo que se adjunta al arrastrarlo a la terminal? El código se cita con `@`.
pub fn is_attachable(path: &Path) -> bool {
    is_image(path)
        || matches!(
            extension(path).as_str(),
            "pdf" | "docx" | "xlsx" | "pptx" | "csv"
        )
}

/// La salida de un conversor instalado, o `None` si no está o no pudo.
fn convert(program: &str, args: &[&str], path: &Path) -> Option<String> {
    let mut cmd = Command::new(program);
    for a in args {
        if *a == "{}" {
            cmd.arg(path);
        } else {
            cmd.arg(a);
        }
    }
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.success() && !text.trim().is_empty()).then_some(text)
}

/// Lee y prepara `path`. Bloquea: se llama fuera del loop de la TUI.
pub fn load(path: PathBuf) -> Preview {
    let body = body(&path);
    Preview { path, body }
}

fn body(path: &Path) -> Body {
    let size = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => return Body::None("Es una carpeta.".into()),
        Err(e) => return Body::None(format!("No se pudo leer: {e}")),
    };
    if is_image(path) {
        if size > MAX_IMAGE {
            return Body::None("La imagen es demasiado grande para verla aquí.".into());
        }
        // Por contenido y no por extensión: un `.png` que en realidad es JPEG también se ve.
        let decoded = image::ImageReader::open(path)
            .and_then(image::ImageReader::with_guessed_format)
            .map_err(|e| e.to_string())
            .and_then(|r| r.decode().map_err(|e| e.to_string()));
        return match decoded {
            Ok(img) if img.width().max(img.height()) > MAX_SIDE => {
                Body::Image(img.resize(MAX_SIDE, MAX_SIDE, FilterType::Triangle))
            }
            Ok(img) => Body::Image(img),
            Err(e) => Body::None(format!("No se pudo leer la imagen: {e}")),
        };
    }
    match extension(path).as_str() {
        "pdf" => {
            return convert("pdftotext", &["-layout", "{}", "-"], path).map_or_else(
                || Body::None("Para ver PDF aquí instala `pdftotext` (poppler).".into()),
                Body::Text,
            );
        }
        "docx" | "xlsx" | "pptx" | "odt" | "epub" => {
            return convert("pandoc", &["-t", "gfm", "{}"], path).map_or_else(
                || Body::None("Para ver este documento aquí instala `pandoc`.".into()),
                Body::Markdown,
            );
        }
        _ => {}
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| {
        use std::io::Read;
        f.take(MAX_TEXT as u64).read_to_end(&mut bytes)
    });
    if let Err(e) = read {
        return Body::None(format!("No se pudo leer: {e}"));
    }
    if bytes.contains(&0) {
        return Body::None("Es un archivo binario.".into());
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    match extension(path).as_str() {
        "md" | "markdown" => Body::Markdown(text),
        _ => Body::Text(text),
    }
}

impl Preview {
    /// Las líneas para un panel de `width` × `height` celdas.
    pub fn lines(&self, width: u16, height: u16, theme: &Theme) -> Vec<Line<'static>> {
        let w = usize::from(width);
        match &self.body {
            Body::Image(img) => half_blocks(img, width, height),
            Body::Markdown(t) => crate::markdown::render(t, w, theme),
            Body::Text(t) => t
                .lines()
                .map(|l| Line::raw(l.replace('\t', "    ")))
                .collect(),
            Body::None(why) => vec![Line::raw(why.clone())],
        }
    }
}

/// La imagen ajustada al panel: cada celda lleva dos píxeles, el de arriba en el color del texto
/// y el de abajo en el fondo. Lo transparente deja ver la terminal.
fn half_blocks(img: &DynamicImage, width: u16, height: u16) -> Vec<Line<'static>> {
    let (w, h) = (u32::from(width.max(1)), u32::from(height.max(1)) * 2);
    // Una imagen pequeña (un icono) se ve a su tamaño, sin inflarla.
    let img = if img.width() > w || img.height() > h {
        img.resize(w, h, FilterType::Triangle)
    } else {
        img.clone()
    };
    let color = |x: u32, y: u32| -> Option<Color> {
        if y >= img.height() {
            return None;
        }
        let Rgba([r, g, b, a]) = img.get_pixel(x, y);
        (a >= 128).then_some(Color::Rgb(r, g, b))
    };
    (0..img.height().div_ceil(2))
        .map(|row| {
            let cells =
                (0..img.width()).map(|x| match (color(x, row * 2), color(x, row * 2 + 1)) {
                    (Some(top), Some(bottom)) => {
                        Span::styled("▀", Style::default().fg(top).bg(bottom))
                    }
                    (Some(top), None) => Span::styled("▀", Style::default().fg(top)),
                    (None, Some(bottom)) => Span::styled("▄", Style::default().fg(bottom)),
                    (None, None) => Span::raw(" "),
                });
            Line::from(cells.collect::<Vec<_>>())
        })
        .collect()
}

/// Abre `path` con el programa que el sistema tenga asociado.
pub fn open_in_system(path: &Path) -> std::io::Result<()> {
    let mut cmd = if cfg!(windows) {
        // `explorer` recibe la ruta como un solo argumento, sin pasar por un shell.
        Command::new("explorer")
    } else if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    let mut child = cmd
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn an_image_is_drawn_with_two_pixels_per_cell() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        let mut img = image::RgbaImage::from_pixel(2, 3, Rgba([10, 20, 30, 255]));
        img.put_pixel(1, 2, Rgba([0, 0, 0, 0]));
        img.save(&path).unwrap();
        let lines = load(path).lines(40, 10, &Theme::default());
        assert_eq!(lines.iter().map(text).collect::<Vec<_>>(), ["▀▀", "▀ "]);
        assert_eq!(lines[0].spans[0].style.bg, Some(Color::Rgb(10, 20, 30)));
        assert_eq!(lines[1].spans[0].style.bg, None);
    }

    #[test]
    fn a_big_image_fits_the_panel_and_keeps_its_shape() {
        let img = DynamicImage::new_rgb8(200, 100);
        let lines = half_blocks(&img, 40, 40);
        assert_eq!((lines[0].width(), lines.len()), (40, 10));
    }

    #[test]
    fn text_binary_and_missing_files_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, body: &[u8]| {
            let p = dir.path().join(name);
            std::fs::write(&p, body).unwrap();
            p
        };
        let show = |p: PathBuf| text(&load(p).lines(80, 10, &Theme::default())[0]);
        assert_eq!(show(file("a.md", b"# Hola")), "Hola");
        assert_eq!(show(file("a.csv", b"a,b\n")), "a,b");
        assert_eq!(show(file("a.bin", b"a\0b")), "Es un archivo binario.");
        assert!(show(file("rota.png", b"nada")).contains("No se pudo leer"));
        assert!(show(dir.path().join("no-existe")).contains("No se pudo leer"));
    }
}
