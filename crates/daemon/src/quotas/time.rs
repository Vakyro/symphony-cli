//! Utilidades puras de fecha y hora para ventanas de cuota (P22.A4).
//!
//! Parsea fechas ISO-8601 / RFC 3339 y fechas `YYYY-MM-DD` sin dependencias externas,
//! y formatea reinicios en hora local usando `strftime(..., 'localtime')` de SQLite
//! (ya presente en el daemon, sin `unsafe` ni crates nuevos).

use rusqlite::Connection;

/// Convierte un timestamp ISO-8601 (`2026-12-10T06:29:59.659049+00:00`,
/// `2026-12-17T02:34:42Z`) o una fecha `YYYY-MM-DD` (`2027-01-01`) a segundos Unix UTC.
pub fn parse_iso8601_utc(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.len() < 10 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let days = days_from_civil(year, month, day);

    // Fecha sola: `YYYY-MM-DD` → medianoche UTC.
    if s.len() == 10 {
        return days.checked_mul(86_400);
    }

    let sep = *bytes.get(10)?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let rest = s.get(11..)?;
    if rest.len() < 8 {
        return None;
    }
    let rbytes = rest.as_bytes();
    if rbytes.get(2) != Some(&b':') || rbytes.get(5) != Some(&b':') {
        return None;
    }
    let hour: i64 = rest.get(0..2)?.parse().ok()?;
    let minute: i64 = rest.get(3..5)?.parse().ok()?;
    let mut second: i64 = rest.get(6..8)?.parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    if second == 60 {
        second = 59;
    }

    let mut tail = rest.get(8..)?;
    // Fracción de segundos opcional (`.123456`).
    if let Some(after_dot) = tail.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if frac_len == 0 {
            return None;
        }
        tail = after_dot.get(frac_len..)?;
    }

    let offset_secs = parse_tz_offset(tail)?;
    let local_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    local_secs.checked_sub(offset_secs)
}

fn parse_tz_offset(tail: &str) -> Option<i64> {
    if tail.is_empty() || tail == "Z" || tail == "z" {
        return Some(0);
    }
    let sign = match tail.as_bytes().first()? {
        b'+' => 1_i64,
        b'-' => -1_i64,
        _ => return None,
    };
    let body = tail.get(1..)?;
    let (h_str, m_str) = if let Some((h, m)) = body.split_once(':') {
        (h, m)
    } else if body.len() == 4 {
        (body.get(0..2)?, body.get(2..4)?)
    } else {
        return None;
    };
    if h_str.len() != 2 || m_str.len() != 2 {
        return None;
    }
    let h: i64 = h_str.parse().ok()?;
    let m: i64 = m_str.parse().ok()?;
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    Some(sign * (h * 3_600 + m * 60))
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Días desde `1970-01-01` (algoritmo civil de Howard Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Convierte días desde `1970-01-01` a `(año, mes, día)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

/// Formatea un epoch en segundos a `YYYY-MM-DD HH:MM UTC` (respaldo determinista sin zona horaria).
pub fn format_utc(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

/// Formatea un epoch en segundos en hora local (`YYYY-MM-DD HH:MM`) vía SQLite.
/// Si la consulta falla, cae al formato UTC.
pub fn format_local(conn: Option<&Connection>, epoch_secs: i64) -> String {
    if let Some(c) = conn
        && let Ok(Some(formatted)) = c.query_row(
            "SELECT strftime('%Y-%m-%d %H:%M', ?1, 'unixepoch', 'localtime')",
            [epoch_secs],
            |r| r.get::<_, Option<String>>(0),
        )
    {
        return formatted;
    }
    format_utc(epoch_secs)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_and_dates() {
        assert_eq!(parse_iso8601_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_utc("2027-01-01"), Some(1_798_761_600));
        assert_eq!(
            parse_iso8601_utc("2026-12-10T06:29:59.659049+00:00"),
            Some(1_796_884_199)
        );
        assert_eq!(
            parse_iso8601_utc("2026-12-17T02:34:42Z"),
            Some(1_797_474_882)
        );
        // Offset negativo: 2026-12-10 00:00:00-08:00 == 2026-12-10 08:00:00Z
        assert_eq!(
            parse_iso8601_utc("2026-12-10T00:00:00-08:00"),
            parse_iso8601_utc("2026-12-10T08:00:00Z")
        );
    }

    #[test]
    fn rejects_invalid_timestamps() {
        for bad in [
            "",
            "2026-13-01",
            "2026-02-29",
            "2026-12-10T25:00:00Z",
            "no-es-fecha",
            "2026-12-10T06:29:59.Z",
        ] {
            assert_eq!(parse_iso8601_utc(bad), None, "debía fallar: {bad}");
        }
    }

    #[test]
    fn formats_utc_and_local() {
        assert_eq!(format_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_utc(1_797_474_882), "2026-12-17 02:34 UTC");
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let local = format_local(Some(&conn), 1_797_474_882);
        // Formato esperado: `YYYY-MM-DD HH:MM` (16 caracteres).
        assert_eq!(local.len(), 16, "local: {local}");
        assert_eq!(&local[4..5], "-");
        assert_eq!(&local[10..11], " ");
        assert_eq!(&local[13..14], ":");
    }
}
