//! Nombre visible de un agente: una palabra musical en vez de `#3` / `agent-003`.
//!
//! Sale del número interno (monótono por proyecto), así que no hace falta guardarlo: los
//! primeros 48 agentes son `allegro`, `adagio`…; después se combinan (`allegro-adagio`).

const WORDS: [&str; 48] = [
    "allegro", "adagio", "andante", "presto", "largo", "lento", "vivace", "coda", "fuga", "rondo",
    "tempo", "forte", "piano", "legato", "staccato", "sonata", "preludio", "nocturno", "minueto",
    "scherzo", "bolero", "tango", "son", "huapango", "cumbia", "danzon", "bajo", "viola", "oboe",
    "fagot", "arpa", "flauta", "cello", "corno", "tuba", "timbal", "clave", "maraca", "guiro",
    "acorde", "compas", "motivo", "himno", "aria", "canon", "coral", "eco", "pulso",
];

/// `1` → `allegro`, `48` → `pulso`, `49` → `allegro-allegro`, `50` → `adagio-allegro`.
pub fn agent_name(number: i64) -> String {
    let len = WORDS.len() as i64;
    let i = (number.max(1) - 1) as u64 as i64;
    let first = WORDS[(i % len) as usize];
    match i / len {
        0 => first.to_string(),
        round => format!("{first}-{}", WORDS[((round - 1) % len) as usize]),
    }
}

/// Inverso de [`agent_name`]: `adagio` → `2`. `None` si no es un nombre de agente.
pub fn agent_number(name: &str) -> Option<i64> {
    let len = WORDS.len() as i64;
    let pos = |w: &str| WORDS.iter().position(|x| *x == w).map(|p| p as i64);
    match name.trim().to_lowercase().split_once('-') {
        None => pos(name.trim().to_lowercase().as_str()).map(|p| p + 1),
        Some((a, b)) => Some((pos(b)? + 1) * len + pos(a)? + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_reversible() {
        let mut seen = std::collections::HashSet::new();
        for n in 1..=600 {
            let name = agent_name(n);
            assert!(
                !name.chars().any(|c| c.is_ascii_digit() || c == ' '),
                "{name}"
            );
            assert!(seen.insert(name.clone()), "repetido: {name}");
            assert_eq!(agent_number(&name), Some(n), "{name}");
        }
        assert_eq!(agent_name(1), "allegro");
        assert_eq!(agent_number("nada"), None);
    }
}
