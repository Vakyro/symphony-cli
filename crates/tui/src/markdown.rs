//! Markdown de las respuestas del agente a líneas de la terminal: títulos, viñetas, citas,
//! bloques de código, `código`, **negrita** y *cursiva*. Lo que no reconoce se muestra tal cual:
//! nunca esconde texto.
// ponytail: por líneas y sin anidar énfasis; si hace falta CommonMark completo, `pulldown-cmark`.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Theme;

type Cell = (char, Style);

fn fg(color: Option<ratatui::style::Color>) -> Style {
    color.map_or_else(Style::default, |c| Style::default().fg(c))
}

/// Parte `cells` en líneas de a lo sumo `width`, cortando en espacios cuando se puede. Las
/// líneas de continuación llevan `hang` espacios de sangría.
pub fn wrap_cells(cells: &[Cell], width: usize, hang: usize) -> Vec<Vec<Cell>> {
    let width = width.max(1);
    let hang = if hang * 2 < width { hang } else { 0 };
    let mut out = Vec::new();
    let mut rest = cells;
    let mut indent = 0;
    loop {
        let room = width - indent;
        let mut line = vec![(' ', Style::default()); indent];
        if rest.len() <= room {
            line.extend_from_slice(rest);
            out.push(line);
            return out;
        }
        // El último espacio que cabe; sin él, la palabra se parte a la fuerza.
        let cut = rest[..=room]
            .iter()
            .rposition(|(c, _)| *c == ' ')
            .filter(|i| *i > 0 && rest[..*i].iter().any(|(c, _)| *c != ' '));
        let (take, skip) = cut.map_or((room, room), |i| (i, i + 1));
        line.extend_from_slice(&rest[..take]);
        out.push(line);
        rest = &rest[skip..];
        indent = hang;
    }
}

/// Junta celdas vecinas del mismo estilo.
pub fn spans(cells: Vec<Cell>) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    for (c, style) in cells {
        match out.last_mut().filter(|s| s.style == style) {
            Some(last) => last.content.to_mut().push(c),
            None => out.push(Span::styled(c.to_string(), style)),
        }
    }
    out
}

/// `código`, **negrita** y *cursiva* dentro de una línea. Un delimitador sin cierre es texto.
fn inline(text: &str, base: Style, theme: &Theme, out: &mut Vec<Cell>) {
    let mut rest = text;
    let mut prev = ' ';
    while let Some(c) = rest.chars().next() {
        let delim = ["**", "`", "*"]
            .into_iter()
            .find(|d| rest.starts_with(d))
            .filter(|d| *d != "*" || !prev.is_alphanumeric());
        if let Some(d) = delim {
            let body = &rest[d.len()..];
            let closed = body.find(d).filter(|end| {
                let b = &body[..*end];
                *end > 0 && (d == "`" || (!b.starts_with(' ') && !b.ends_with(' ')))
            });
            if let Some(end) = closed {
                let style = match d {
                    "`" => base.patch(fg(theme.accent)),
                    "**" => base.add_modifier(Modifier::BOLD),
                    _ => base.add_modifier(Modifier::ITALIC),
                };
                out.extend(body[..end].chars().map(|c| (c, style)));
                rest = &body[end + d.len()..];
                prev = ' ';
                continue;
            }
        }
        // `[texto](destino)`: se lee el texto; el destino solo si es una página (la ruta de un
        // archivo local no aporta y ocupa tres líneas).
        if c == '['
            && let Some((label, target, after)) = link(rest)
        {
            let style = base
                .patch(fg(theme.accent))
                .add_modifier(Modifier::UNDERLINED);
            out.extend(label.chars().map(|c| (c, style)));
            if target.starts_with("http") && target != label {
                out.extend(format!(" ({target})").chars().map(|c| (c, fg(theme.muted))));
            }
            rest = after;
            prev = ' ';
            continue;
        }
        out.push((c, base));
        prev = c;
        rest = &rest[c.len_utf8()..];
    }
}

/// `[texto](destino)` al inicio de `s`: texto, destino y lo que sigue.
fn link(s: &str) -> Option<(&str, &str, &str)> {
    let (label, rest) = s.strip_prefix('[')?.split_once("](")?;
    let (target, after) = rest.split_once(')')?;
    (!label.is_empty() && !label.contains(['[', ']']) && !target.is_empty())
        .then_some((label, target, after))
}

/// Largo del prefijo de lista (`- `, `* `, `12. `) de una línea ya sin sangría.
fn list_marker(line: &str) -> Option<usize> {
    if line.starts_with("- ") || line.starts_with("* ") || line.starts_with("+ ") {
        return Some(2);
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    ((1..=3).contains(&digits) && line[digits..].starts_with(". ")).then_some(digits + 2)
}

pub fn render(text: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut in_code = false;
    for raw in text.lines() {
        let line = raw.replace('\t', "    ");
        let body = line.trim_start();
        let pad = line.len() - body.len();
        if body.starts_with("```") {
            in_code = !in_code;
            let lang = body.trim_matches('`').trim();
            if in_code && !lang.is_empty() {
                out.push(Line::from(Span::styled(lang.to_string(), fg(theme.muted))));
            }
            continue;
        }
        let mut cells: Vec<Cell> = Vec::new();
        let mut hang = pad;
        if in_code {
            cells.extend([('▏', fg(theme.border)), (' ', Style::default())]);
            cells.extend(line.chars().map(|c| (c, fg(theme.accent))));
            hang = 2;
        } else if let Some(title) = body
            .strip_prefix('#')
            .map(|t| t.trim_start_matches('#'))
            .and_then(|t| t.strip_prefix(' '))
        {
            let style = fg(theme.brand).add_modifier(Modifier::BOLD);
            inline(title, style, theme, &mut cells);
        } else if body.len() >= 3
            && ["-", "*", "_"]
                .iter()
                .any(|r| body.replace(r, "").is_empty())
        {
            cells.extend((0..width.min(24)).map(|_| ('─', fg(theme.border))));
        } else if let Some(quote) = body.strip_prefix('>') {
            cells.extend([('│', fg(theme.border)), (' ', Style::default())]);
            inline(quote.trim_start(), fg(theme.muted), theme, &mut cells);
            hang = 2;
        } else {
            cells.extend((0..pad).map(|_| (' ', Style::default())));
            let marker = list_marker(body).unwrap_or(0);
            if marker == 2 {
                cells.extend([('•', fg(theme.brand)), (' ', Style::default())]);
            } else {
                cells.extend(body[..marker].chars().map(|c| (c, fg(theme.brand))));
            }
            hang = pad + marker;
            inline(&body[marker..], Style::default(), theme, &mut cells);
        }
        out.extend(
            wrap_cells(&cells, width, hang)
                .into_iter()
                .map(|l| Line::from(spans(l))),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str, width: usize) -> Vec<String> {
        render(text, width, &Theme::default())
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn the_syntax_disappears_and_the_text_stays() {
        assert_eq!(
            plain("## Plan\n- **uno** y `dos`\n1. tres\n> cita\n---", 40),
            [
                "Plan",
                "• uno y dos",
                "1. tres",
                "│ cita",
                "────────────────────────"
            ]
        );
    }

    #[test]
    fn unclosed_or_ordinary_symbols_are_text() {
        for s in [
            "2 * 3 * 4",
            "a ** b",
            "`sin cerrar",
            "snake*case*x",
            "#hashtag",
        ] {
            assert_eq!(plain(s, 40), [s]);
        }
    }

    #[test]
    fn links_show_their_text_and_only_web_targets() {
        assert_eq!(
            plain(
                "ver [ideas.md](file:///C:/x/ideas.md) y [docs](https://a.b/c).",
                80
            ),
            ["ver ideas.md y docs (https://a.b/c)."]
        );
        for s in ["a[0](b", "[x] (y)", "[](z)"] {
            assert_eq!(plain(s, 40), [s]);
        }
    }

    #[test]
    fn code_blocks_are_literal_and_keep_their_indent() {
        assert_eq!(
            plain("```rust\nfn a() {\n    **x**\n}\n```\nfin", 40),
            ["rust", "▏ fn a() {", "▏     **x**", "▏ }", "fin"]
        );
    }

    #[test]
    fn long_lines_wrap_with_a_hanging_indent_and_lose_nothing() {
        assert_eq!(plain("- uno dos tres", 9), ["• uno dos", "  tres"]);
        assert_eq!(plain("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(plain("", 4), Vec::<String>::new());
    }
}
