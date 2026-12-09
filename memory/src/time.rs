//! Время в формате владельца: `ГГГГ-ММ-ДД` или `ГГГГ-ММ-ДДTЧЧ:ММ:ССZ` (UTC), `MEMORY_V1.md` §10.
//!
//! Внутри — миллисекунды Unix, как во всех историях Авроры.

const MS_PER_DAY: i64 = 86_400_000;

/// Дней от 1970-01-01 до даты (пролептический григорианский календарь).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn number(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Разбирает дату или момент времени UTC в мс Unix. Годы 1900–9999.
///
/// # Errors
/// Текст ошибки, если формат не подходит или дата не существует.
pub fn parse_utc(text: &str) -> Result<i64, String> {
    let error = || format!("время `{text}`: ожидается ГГГГ-ММ-ДД или ГГГГ-ММ-ДДTЧЧ:ММ:ССZ (UTC)");
    let (date, time) = match text.split_once('T') {
        Some((date, rest)) => (date, Some(rest.strip_suffix('Z').ok_or_else(error)?)),
        None => (text, None),
    };
    let mut parts = date.split('-');
    let (Some(y), Some(m), Some(d), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(error());
    };
    if y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return Err(error());
    }
    let (year, month, day) = (
        number(y).ok_or_else(error)?,
        number(m).ok_or_else(error)?,
        number(d).ok_or_else(error)?,
    );
    if !(1900..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
    {
        return Err(error());
    }
    let mut ms = days_from_civil(year, month, day) * MS_PER_DAY;
    if let Some(time) = time {
        let mut parts = time.split(':');
        let (Some(h), Some(mi), Some(s), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(error());
        };
        if h.len() != 2 || mi.len() != 2 || s.len() != 2 {
            return Err(error());
        }
        let (h, mi, s) = (
            number(h).ok_or_else(error)?,
            number(mi).ok_or_else(error)?,
            number(s).ok_or_else(error)?,
        );
        if h > 23 || mi > 59 || s > 59 {
            return Err(error());
        }
        ms += ((h * 60 + mi) * 60 + s) * 1000;
    }
    Ok(ms)
}

/// Записывает мс Unix как `ГГГГ-ММ-ДДTЧЧ:ММ:СС.мммZ`.
#[must_use]
pub fn format_utc(ms: i64) -> String {
    let days = ms.div_euclid(MS_PER_DAY);
    let rest = ms.rem_euclid(MS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let (secs, millis) = (rest / 1000, rest % 1000);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dates_and_moments() {
        assert_eq!(parse_utc("1970-01-01"), Ok(0));
        assert_eq!(parse_utc("1970-01-02T00:00:01Z"), Ok(MS_PER_DAY + 1000));
        assert_eq!(parse_utc("2026-12-09"), Ok(1_796_774_400_000));
        assert_eq!(parse_utc("2024-02-29"), Ok(1_709_164_800_000));
        for bad in [
            "",
            "2026-12-9",
            "2026-13-01",
            "2025-02-29",
            "2026-12-09T24:00:00Z",
            "2026-12-09T10:00:00",
            "2026-12-09T10:00Z",
            "+2026-12-09",
            "1800-01-01",
            "2026-12-09T10:00:00+03:00",
        ] {
            assert!(parse_utc(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn formats_and_round_trips() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_utc(-1), "1969-12-31T23:59:59.999Z");
        let ms = parse_utc("2026-12-09T15:07:39Z").unwrap();
        assert_eq!(format_utc(ms), "2026-12-09T15:07:39.000Z");
        for days in [-1000_i64, 0, 59, 60, 365, 11_016, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }
}
