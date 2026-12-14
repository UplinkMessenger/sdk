//! Plain text and numbers as every library reads them (`PROTOCOL.md`): what is trimmed, which characters are format
//! characters, and which JSON numbers are numbers at all. The same rules in the TypeScript, Go and Dart libraries,
//! held by `vectors/core.json`, so that no packet reads one way here and another there.

use serde_json::Value;

/// The most characters in a message's words, or an edit's.
pub const WORDS_MOST: usize = 4000;
/// The most characters in a name (a message's `n`, a hello's).
pub const NAME_MOST: usize = 64;
/// The largest roster version or epoch.
pub const VERSION_MOST: i64 = 2_147_483_647;
/// The largest time (`at`, `ed`): 2^53 − 1, the largest whole number every library holds exactly.
pub const TIME_MOST: u64 = 9_007_199_254_740_991;
/// How far after the reader's clock a message or edit may be dated.
pub const AHEAD_MOST_MS: u64 = 5 * 60 * 1000;

/// How many objects and arrays deep a packet may nest.
pub const DEPTH_MOST: usize = 64;
/// How deep a message may: less, so that one in a history never makes the history too deep to read.
pub const MESSAGE_DEPTH_MOST: usize = 48;

/// How many objects and arrays deep `v` nests: a number is 0, `{}` is 1.
pub fn depth(v: &Value) -> usize {
    match v {
        Value::Object(o) => 1 + o.values().map(depth).max().unwrap_or(0),
        Value::Array(a) => 1 + a.iter().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// The JSON `s` is, where it nests no more than [DEPTH_MOST] objects and arrays. Counted in the text, as the other
/// libraries count it while they read: a value said again under the same key is gone once read, and was still too deep.
pub fn read_json(s: &str) -> Option<Value> {
    let (mut deep, mut quoted, mut escaped) = (0usize, false, false);
    for b in s.bytes() {
        if quoted {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => quoted = true,
            b'{' | b'[' => {
                deep += 1;
                if deep > DEPTH_MOST {
                    return None;
                }
            }
            b'}' | b']' => deep = deep.saturating_sub(1),
            _ => {}
        }
    }
    serde_json::from_str(s).ok()
}

/// Whether every library writes `v` again as it came, so a signature over it checks out in all of them: whole numbers
/// of [TIME_MOST] at most either way, and no key that is itself a whole number (JavaScript puts those first).
pub fn same_everywhere(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) | Value::String(_) => true,
        Value::Number(n) => n.as_i64().is_some_and(|n| n.unsigned_abs() <= TIME_MOST),
        Value::Array(a) => a.iter().all(same_everywhere),
        Value::Object(o) => o.iter().all(|(k, v)| !is_index(k) && same_everywhere(v)),
    }
}

/// Whether a key is a whole number as JavaScript counts them: digits, none of them a needless 0 in front.
pub fn is_index(k: &str) -> bool {
    k == "0" || (!k.is_empty() && !k.starts_with('0') && k.bytes().all(|b| b.is_ascii_digit()))
}

/// `s` with Unicode white space taken off both ends.
pub fn trim(s: &str) -> &str {
    s.trim()
}

/// `s` trimmed and cut at `most` characters.
pub fn cut(s: &str, most: usize) -> String {
    trim(s).chars().take(most).collect()
}

/// Whether `c` is one of the format characters every library refuses where they could hide what a link is.
pub fn is_format(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB
        | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001
        | 0xE0020..=0xE007F)
}

/// `v` where it is a JSON integer (no `.`, `e` or `E` written) between `lo` and `hi`.
pub fn int_in(v: Option<&Value>, lo: i64, hi: i64) -> Option<i64> {
    // serde_json reads a number written with `.` or an exponent as a float, which as_i64 refuses.
    let n = v?.as_i64()?;
    (lo..=hi).contains(&n).then_some(n)
}

/// `v` where it is a time: a JSON integer from 0 to [TIME_MOST].
pub fn time_of(v: Option<&Value>) -> Option<u64> {
    let n = v?.as_u64()?;
    (n <= TIME_MOST).then_some(n)
}

/// A time (milliseconds since 1970) as ISO 8601 in UTC with milliseconds, as JavaScript's `toISOString` writes it:
/// `2026-12-13T10:00:00.000Z`.
pub fn iso_time(ms: u64) -> String {
    let (days, rest) = ((ms / 86_400_000) as i64, ms % 86_400_000);
    // Days since 1970 to a date (Howard Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, mi, s, milli) = (
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000,
    );
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else {
        format!("+{y:06}")
    };
    format!("{year}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{milli:03}Z")
}

/// Whether `s` is an install's name: 32 lowercase hex digits.
pub fn is_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether `s` is `n` lowercase hex digits.
pub fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn depth_counts_objects_and_arrays() {
        assert_eq!(depth(&json!(1)), 0);
        assert_eq!(depth(&json!({"a": [1, {"b": {}}], "c": []})), 4);
    }

    #[test]
    fn depth_is_counted_in_the_text() {
        let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(read_json(&deep(DEPTH_MOST)).is_some());
        assert!(read_json(&deep(DEPTH_MOST + 1)).is_none());
        // Said again under the same key, the deep value is gone once read.
        assert!(read_json(&format!(r#"{{"a":{},"a":1}}"#, deep(DEPTH_MOST))).is_none());
        // Brackets in a string nest nothing, after an escaped quote too.
        assert!(read_json(&format!(r#"["\"{}"]"#, "[".repeat(200))).is_some());
    }

    #[test]
    fn numbers_are_integers_in_range() {
        let v: Value =
            serde_json::from_str(r#"[1, 1.0, 1e0, -1, 2147483648, 9007199254740992]"#).unwrap();
        assert_eq!(int_in(v.get(0), 0, VERSION_MOST), Some(1));
        assert_eq!(int_in(v.get(1), 0, VERSION_MOST), None);
        assert_eq!(int_in(v.get(2), 0, VERSION_MOST), None);
        assert_eq!(int_in(v.get(3), 0, VERSION_MOST), None);
        assert_eq!(int_in(v.get(4), 0, VERSION_MOST), None);
        assert_eq!(time_of(v.get(5)), None);
        assert_eq!(time_of(Some(&json!(TIME_MOST))), Some(TIME_MOST));
        assert_eq!(iso_time(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_time(1_765_000_000_123), "2025-12-06T05:46:40.123Z");
        assert_eq!(iso_time(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn white_space_and_format() {
        assert_eq!(trim("\u{85} a \u{3000}"), "a");
        assert_eq!(trim("\u{feff}"), "\u{feff}");
        assert!(is_format('\u{202e}') && is_format('\u{feff}') && !is_format('a'));
    }
}
