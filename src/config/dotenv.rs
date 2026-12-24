//! The `.env` format, read with the rules of godotenv 1.5 (which the Go
//! implementation used), so existing files mean the same thing:
//!
//! - blank lines and lines starting with `#` are ignored;
//! - `export KEY=value` and `KEY: value` are accepted;
//! - `'single quotes'` are literal; `"double quotes"` may span lines and
//!   understand `\n`, `\r` and `\<char>` escapes;
//! - an unquoted value ends at ` #` (an inline comment) and is trimmed;
//! - `$KEY` and `${KEY}` in unquoted and double-quoted values expand to an
//!   earlier key of the file, else to the environment; `\$` is a literal
//!   `$`.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

static EXPAND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\\)?(\$)(\()?\{?([A-Z0-9_]+)?\}?").unwrap());

fn expand(v: &str, m: &HashMap<String, String>) -> String {
    EXPAND
        .replace_all(v, |c: &regex::Captures<'_>| {
            let whole = &c[0];
            if c.get(1).is_some() || c.get(3).is_some() {
                return whole[1..].to_string();
            }
            match c.get(4) {
                Some(k) => m.get(k.as_str()).cloned().or_else(|| std::env::var(k.as_str()).ok()).unwrap_or_default(),
                None => whole.to_string(),
            }
        })
        .into_owned()
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// Parse `.env` content into a map. Later keys win.
pub fn parse(src: &str) -> Result<HashMap<String, String>, String> {
    let src = src.replace("\r\n", "\n");
    let mut m = HashMap::new();
    let mut rest = src.as_str();
    let mut line_no = 0usize;
    while !rest.is_empty() {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        line_no += 1;
        rest = after;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").map(str::trim_start).unwrap_or(trimmed);
        let sep = body.find(['=', ':']).ok_or_else(|| format!("line {line_no}: no '=' in {trimmed:?}"))?;
        let key = body[..sep].trim();
        if key.is_empty() || key.chars().any(|c| c.is_whitespace()) {
            return Err(format!("line {line_no}: invalid key in {trimmed:?}"));
        }
        let raw = body[sep + 1..].trim_start();
        let value = match raw.chars().next() {
            Some(q @ ('\'' | '"')) => {
                // Find the closing quote, possibly on a later line.
                let mut text = raw[1..].to_string();
                let close = loop {
                    if let Some(i) = closing(&text, q) {
                        break i;
                    }
                    if rest.is_empty() {
                        return Err(format!("line {line_no}: unterminated quoted value for {key}"));
                    }
                    let (next, after) = rest.split_once('\n').unwrap_or((rest, ""));
                    line_no += 1;
                    rest = after;
                    text.push('\n');
                    text.push_str(next);
                };
                let inner = &text[..close];
                if q == '\'' { inner.to_string() } else { expand(&unescape(inner), &m) }
            }
            _ => {
                let v = match raw.find(" #").or_else(|| raw.find("\t#")) {
                    Some(i) => &raw[..i],
                    None if raw.starts_with('#') => "",
                    None => raw,
                };
                expand(v.trim(), &m)
            }
        };
        m.insert(key.to_string(), value);
    }
    Ok(m)
}

/// Index of the closing quote `q` in `s`, skipping escaped ones in
/// double-quoted values.
fn closing(s: &str, q: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if q == '"' && c == '\\' && !escaped {
            escaped = true;
            continue;
        }
        if c == q && !escaped {
            return Some(i);
        }
        escaped = false;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn godotenv_rules() {
        let m = parse(
            "# comment\n\nA=1   # inline\nexport B=\"two words\"\nC='lit $A # not a comment'\nD: yaml\n\
             E=\"line1\\nline2 \\\"q\\\" $A\"\nF=${A}x\nG=\\$A\nH=\"multi\nline\"\nI=\nJ=#\n",
        )
        .unwrap();
        let get = |k: &str| m.get(k).map(String::as_str);
        assert_eq!(get("A"), Some("1"));
        assert_eq!(get("B"), Some("two words"));
        assert_eq!(get("C"), Some("lit $A # not a comment"));
        assert_eq!(get("D"), Some("yaml"));
        assert_eq!(get("E"), Some("line1\nline2 \"q\" 1"));
        assert_eq!(get("F"), Some("1x"));
        assert_eq!(get("G"), Some("$A"));
        assert_eq!(get("H"), Some("multi\nline"));
        assert_eq!(get("I"), Some(""));
        assert_eq!(get("J"), Some(""));
        assert!(parse("NOVALUE\n").is_err());
        assert!(parse("A=\"open\n").is_err());
    }
}
