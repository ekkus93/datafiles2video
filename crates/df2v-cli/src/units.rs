//! Parsing and formatting of durations, sizes, percentages and dates.
//!
//! The parsers are shared with the multi-video splitting options (SPEC §9.4).

/// Parse a duration such as `90s`, `45m`, `1h30m`, `1h30m15s` or `2.5m`.
/// A bare number means seconds. Returns seconds; must be greater than zero.
pub fn parse_duration(s: &str) -> Result<f64, String> {
    let t = s.trim().to_ascii_lowercase();
    if t.is_empty() {
        return Err("empty duration".into());
    }
    if let Ok(v) = t.parse::<f64>() {
        return check_positive(v, s);
    }
    let mut total = 0.0;
    let mut rest = t.as_str();
    let mut last_rank = u8::MAX;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .ok_or_else(|| format!("invalid duration `{s}` (missing unit; try 90s, 45m, 1h30m)"))?;
        let (num, tail) = rest.split_at(end);
        let value: f64 = num
            .parse()
            .map_err(|_| format!("invalid duration `{s}` (try 90s, 45m, 1h30m)"))?;
        let mut chars = tail.chars();
        let (mult, rank) = match chars.next() {
            Some('h') => (3600.0, 2),
            Some('m') => (60.0, 1),
            Some('s') => (1.0, 0),
            _ => return Err(format!("invalid duration `{s}` (units are h, m, s)")),
        };
        if rank >= last_rank {
            return Err(format!("invalid duration `{s}` (units out of order)"));
        }
        last_rank = rank;
        total += value * mult;
        rest = chars.as_str();
    }
    check_positive(total, s)
}

fn check_positive(v: f64, orig: &str) -> Result<f64, String> {
    if v.is_finite() && v > 0.0 {
        Ok(v)
    } else {
        Err(format!("duration `{orig}` must be greater than zero"))
    }
}

/// Parse a size such as `500M`, `2G`, `1.5G`, `64K` or `1000` (bytes).
/// Units are powers of 1024; an optional trailing `B`/`iB` is accepted.
pub fn parse_size(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_lowercase();
    let t = t.strip_suffix('b').unwrap_or(&t);
    let t = t.strip_suffix('i').unwrap_or(t);
    let (num, mult) = match t.chars().last() {
        Some('k') => (&t[..t.len() - 1], 1u64 << 10),
        Some('m') => (&t[..t.len() - 1], 1 << 20),
        Some('g') => (&t[..t.len() - 1], 1 << 30),
        Some('t') => (&t[..t.len() - 1], 1 << 40),
        _ => (t, 1),
    };
    let value: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("invalid size `{s}` (try 500M, 2G)"))?;
    let bytes = value * mult as f64;
    if !value.is_finite() || value <= 0.0 || bytes >= u64::MAX as f64 {
        return Err(format!("size `{s}` must be greater than zero"));
    }
    Ok(bytes as u64)
}

/// Parse a repair percentage (`15`, `12.5`, `15%`) into thousandths.
pub fn parse_percent_permille(s: &str) -> Result<u16, String> {
    let t = s.trim().trim_end_matches('%').trim();
    let v: f64 = t
        .parse()
        .map_err(|_| format!("invalid percentage `{s}` (try 15 or 12.5)"))?;
    let permille = (v * 10.0).round();
    if !v.is_finite() || !(0.0..=f64::from(u16::MAX)).contains(&permille) {
        return Err(format!("percentage `{s}` is out of range"));
    }
    Ok(permille as u16)
}

/// `1536` -> `1.5 KB`; units are powers of 1024.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

/// `3725.0` -> `1h 02m 05s`; under a minute keeps one decimal.
pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "?".into();
    }
    if secs < 60.0 {
        return format!("{secs:.1}s");
    }
    let total = secs.round() as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else {
        format!("{m}m {s:02}s")
    }
}

/// `YYYY-MM-DD HH:MM:SS UTC` from Unix seconds.
pub fn format_unix_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// Lower-case hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90s").unwrap(), 90.0);
        assert_eq!(parse_duration("45m").unwrap(), 2700.0);
        assert_eq!(parse_duration("1h30m").unwrap(), 5400.0);
        assert_eq!(parse_duration("1H30m15s").unwrap(), 5415.0);
        assert_eq!(parse_duration("2.5m").unwrap(), 150.0);
        assert_eq!(parse_duration("120").unwrap(), 120.0);
        for bad in [
            "", "0", "0s", "-5s", "abc", "1x", "30m1h", "1h1h", "h", "5m3",
        ] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("500M").unwrap(), 500 << 20);
        assert_eq!(parse_size("2G").unwrap(), 2 << 30);
        assert_eq!(parse_size("1.5k").unwrap(), 1536);
        assert_eq!(parse_size("2GiB").unwrap(), 2 << 30);
        assert_eq!(parse_size("100").unwrap(), 100);
        assert_eq!(parse_size("64KB").unwrap(), 64 << 10);
        for bad in ["", "0", "G", "-1M", "x", "1Q", "inf"] {
            assert!(parse_size(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn percents() {
        assert_eq!(parse_percent_permille("15").unwrap(), 150);
        assert_eq!(parse_percent_permille("12.5%").unwrap(), 125);
        assert_eq!(parse_percent_permille("0").unwrap(), 0);
        assert!(parse_percent_permille("-1").is_err());
        assert!(parse_percent_permille("abc").is_err());
        assert!(parse_percent_permille("100000").is_err());
    }

    #[test]
    fn size_format() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(5 << 20), "5.0 MB");
        assert_eq!(format_size(3 << 30), "3.0 GB");
    }

    #[test]
    fn duration_format() {
        assert_eq!(format_duration(4.26), "4.3s");
        assert_eq!(format_duration(65.0), "1m 05s");
        assert_eq!(format_duration(3725.0), "1h 02m 05s");
        assert_eq!(format_duration(f64::NAN), "?");
    }

    #[test]
    fn utc_format() {
        assert_eq!(format_unix_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(format_unix_utc(-86_400), "1969-12-31 00:00:00 UTC");
        assert_eq!(format_unix_utc(951_782_400), "2000-02-29 00:00:00 UTC");
    }

    #[test]
    fn hex_format() {
        assert_eq!(hex(&[0, 1, 0xab]), "0001ab");
    }
}
