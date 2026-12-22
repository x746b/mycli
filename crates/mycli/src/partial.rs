//! Reading a tool call that is still being written, for display only. What runs
//! is the complete input, parsed by the agent.

/// The string value of a top-level `key` in unfinished JSON, as far as it goes.
pub fn field(json: &str, key: &str) -> Option<String> {
    let mut rest = json.trim_start().strip_prefix('{')?;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        let (name, tail, _) = string(rest)?;
        rest = tail.trim_start().strip_prefix(':')?.trim_start();
        if rest.starts_with('"') {
            let (value, tail, closed) = string(rest)?;
            if name == key { return Some(value); }
            if !closed { return None; }
            rest = tail;
        } else {
            if name == key { return None; }
            rest = skip(rest)?;
        }
    }
}

/// The string at the start of `json`, what follows, and whether it is closed.
fn string(json: &str) -> Option<(String, &str, bool)> {
    let json = json.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = json.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((out, &json[at + 1..], true)),
            '\\' => {
                let Some((_, escape)) = chars.next() else { break };
                match escape {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' | 'f' => {}
                    'u' => {
                        let Some(unit) = hex(&mut chars) else { break };
                        // A surrogate pair is two escapes in a row.
                        if (0xD800..0xDC00).contains(&unit) {
                            if chars.next().is_none() || chars.next().is_none() { break; }
                            let Some(low) = hex(&mut chars) else { break };
                            let code = 0x10000 + ((unit - 0xD800) << 10) + low.wrapping_sub(0xDC00) % 0x400;
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        } else {
                            out.push(char::from_u32(unit).unwrap_or('\u{FFFD}'));
                        }
                    }
                    other => out.push(other),
                }
            }
            c => out.push(c),
        }
    }
    Some((out, "", false))
}

fn hex(chars: &mut std::str::CharIndices) -> Option<u32> {
    let mut value = 0;
    for _ in 0..4 { value = value * 16 + chars.next()?.1.to_digit(16)?; }
    Some(value)
}

/// What follows a value that is not a string.
fn skip(json: &str) -> Option<&str> {
    let mut depth = 0;
    let mut rest = json;
    loop {
        match rest.chars().next()? {
            '"' => {
                let (_, tail, closed) = string(rest)?;
                if !closed { return None; }
                rest = tail;
                continue;
            }
            '{' | '[' => depth += 1,
            '}' | ']' if depth == 0 => return Some(rest),
            '}' | ']' => depth -= 1,
            ',' if depth == 0 => return Some(rest),
            _ => {}
        }
        rest = &rest[rest.chars().next()?.len_utf8()..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_prefix_gives_the_value_so_far() {
        let value = "def f():\n\treturn \"é \\ 😀\"\n";
        let json = serde_json::json!({ "a": 1, "nested": {"content": "no", "l": [1, "]"]}, "file_path": "x.py", "content": value }).to_string();
        let escaped = json.replace('é', "\\u00e9").replace('😀', "\\ud83d\\ude00");
        for json in [json, escaped] {
            for end in (0..=json.len()).filter(|end| json.is_char_boundary(*end)) {
                if let Some(part) = field(&json[..end], "content") { assert!(value.starts_with(&part), "{part:?}"); }
            }
            assert_eq!(field(&json, "content").as_deref(), Some(value));
            assert_eq!(field(&json, "file_path").as_deref(), Some("x.py"));
            assert_eq!(field(&json, "a"), None);
            assert_eq!(field(&json, "missing"), None);
        }
        assert_eq!(field("", "content"), None);
        assert_eq!(field("not json", "content"), None);
    }
}
