use crate::error::{bail, Result};

/// Parse a human duration like `30m`, `8h`, `2d`, `45s` (or a bare number of
/// seconds) into seconds.
pub fn parse_duration(s: &str) -> Result<u64> {
    let s = s.trim();
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    let unit: String = s.chars().skip_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        bail!("invalid duration '{s}' (use e.g. 30m, 8h, 2d)");
    }
    let n: u64 = digits.parse()?;
    let multiplier = match unit.as_str() {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => bail!("invalid duration unit '{unit}' in '{s}' (use s, m, h or d)"),
    };
    Ok(n * multiplier)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_unit() {
        assert_eq!(parse_duration("45s").unwrap(), 45);
        assert_eq!(parse_duration("45").unwrap(), 45);
        assert_eq!(parse_duration("30m").unwrap(), 1800);
        assert_eq!(parse_duration("8h").unwrap(), 28800);
        assert_eq!(parse_duration("2d").unwrap(), 172800);
        assert_eq!(parse_duration(" 10m ").unwrap(), 600);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse_duration("").is_err());
        assert!(parse_duration("m").is_err());
        assert!(parse_duration("5x").is_err());
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("-5h").is_err());
    }
}
