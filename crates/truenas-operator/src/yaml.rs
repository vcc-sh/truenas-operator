//! YAML for readers of the 1.1 kind: serde writes and reads YAML 1.2, where only `true`/`false`
//! are booleans, but the Kubernetes tooling and PyYAML on the box read YAML 1.1, where `ON`,
//! `yes`, `n` and friends are booleans too, `1_000` and `0755` are numbers and `53:53` is the
//! sexagesimal 3233. ZFS enums are full of `ON`/`OFF`, so every such scalar is quoted on the way
//! out; a compose is read the way the box reads it on the way in.

use std::collections::HashMap;

use saphyr_parser::{Event, Parser, ScalarStyle};
use serde::Serialize;
use serde_json::{Map, Value};

/// Serialize as one YAML document, quoting scalars a YAML 1.1 reader would not take as strings.
pub fn to_string<T: Serialize>(value: &T) -> Result<String, serde_yaml_ng::Error> {
    Ok(quote_yaml11_scalars(&serde_yaml_ng::to_string(value)?))
}

/// The first document of `text` as PyYAML (YAML 1.1) reads it, as JSON: plain scalars resolve
/// by that version's rules, quoted and block scalars are text, anchors and `<<` merge keys
/// apply, and a key that is not text is spelled the way Python's `json` module spells it. `None`
/// when the text is not YAML.
pub fn read_yaml11(text: &str) -> Option<Value> {
    let mut parser = Parser::new_from_str(text);
    let mut anchors: HashMap<usize, Value> = HashMap::new();
    loop {
        match parser.next_event()?.ok()?.0 {
            Event::StreamStart | Event::DocumentStart(_) => {}
            Event::StreamEnd => return Some(Value::Null),
            _ => break,
        }
    }
    // The first non-structural event is the document's root; the parser does not let us put it
    // back, so start again and skip the same prefix.
    let mut parser = Parser::new_from_str(text);
    while let Some(Ok((event, _))) = parser.next_event() {
        match event {
            Event::StreamStart | Event::DocumentStart(_) => continue,
            event => return read_node(event, &mut parser, &mut anchors),
        }
    }
    None
}

fn read_node(
    event: Event<'_>,
    parser: &mut Parser<'_, saphyr_parser::StrInput<'_>>,
    anchors: &mut HashMap<usize, Value>,
) -> Option<Value> {
    let (anchor, value) = match event {
        Event::Scalar(text, style, anchor, tag) => (anchor, scalar(&text, style, tag.as_deref())),
        Event::Alias(id) => return anchors.get(&id).cloned(),
        Event::SequenceStart(anchor, _) => {
            let mut items = Vec::new();
            loop {
                match parser.next_event()?.ok()?.0 {
                    Event::SequenceEnd => break,
                    event => items.push(read_node(event, parser, anchors)?),
                }
            }
            (anchor, Value::Array(items))
        }
        Event::MappingStart(anchor, _) => {
            let mut map = Map::new();
            let mut merged: Vec<Value> = Vec::new();
            loop {
                let key_event = parser.next_event()?.ok()?.0;
                if matches!(key_event, Event::MappingEnd) {
                    break;
                }
                let merge = matches!(&key_event, Event::Scalar(k, ScalarStyle::Plain, _, None) if k == "<<");
                let key = read_node(key_event, parser, anchors)?;
                let value_event = parser.next_event()?.ok()?.0;
                let value = read_node(value_event, parser, anchors)?;
                if merge {
                    merged.push(value);
                } else {
                    map.insert(key_text(&key), value);
                }
            }
            // `<<` merges the referenced mappings' entries (the first wins among them) under the
            // mapping's own keys, which win over all of them.
            for source in merged {
                let sources: Vec<Value> = match source {
                    Value::Array(items) => items,
                    other => vec![other],
                };
                for s in sources {
                    if let Value::Object(o) = s {
                        for (k, v) in o {
                            map.entry(k).or_insert(v);
                        }
                    }
                }
            }
            (anchor, Value::Object(map))
        }
        Event::Nothing
        | Event::StreamStart
        | Event::StreamEnd
        | Event::DocumentStart(_)
        | Event::DocumentEnd
        | Event::SequenceEnd
        | Event::MappingEnd => return None,
    };
    if anchor != 0 {
        anchors.insert(anchor, value.clone());
    }
    Some(value)
}

/// What one scalar is: a quoted or block scalar is text; a plain one is what YAML 1.1 makes of
/// it (`!!str` keeps it text whatever it looks like).
fn scalar(text: &str, style: ScalarStyle, tag: Option<&saphyr_parser::Tag>) -> Value {
    if style != ScalarStyle::Plain
        || tag.is_some_and(|t| t.handle == "tag:yaml.org,2002:" && t.suffix == "str")
    {
        return Value::String(text.to_string());
    }
    if let Some(v) = yaml11_scalar(text) {
        return v;
    }
    yaml11_float(text).unwrap_or_else(|| Value::String(text.to_string()))
}

/// A YAML 1.1 float: digits with a `.` (or an exponent after one), `_` separators allowed.
/// `.inf`/`.nan` have no JSON spelling and stay text.
fn yaml11_float(s: &str) -> Option<Value> {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    if !body.contains('.') || !body.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let (mantissa, exponent) = body
        .split_once(['e', 'E'])
        .map_or((body, None), |(m, e)| (m, Some(e)));
    let digits_and_dot = |t: &str| {
        t.bytes()
            .all(|b| b.is_ascii_digit() || b == b'_' || b == b'.')
    };
    if !digits_and_dot(mantissa) || mantissa.matches('.').count() != 1 {
        return None;
    }
    if exponent.is_some_and(|e| {
        e.strip_prefix(['+', '-'])
            .unwrap_or(e)
            .parse::<i32>()
            .is_err()
    }) {
        return None;
    }
    let f: f64 = s.replace('_', "").parse().ok()?;
    serde_json::Number::from_f64(f).map(Value::Number)
}

/// How a key that is not text is spelled once Python's `json` module has written the mapping:
/// `on: 1` becomes `{"true": 1}`.
fn key_text(key: &Value) -> String {
    match key {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// A plain scalar serde wrote bare that YAML 1.1 reads as something other than the string it
/// is. A bare decimal (`0`, `1024`) is a number serde wrote, since it quotes a string that looks
/// like one, so it is left alone; everything else serde left bare is a string on its side.
fn misread_by_yaml11(s: &str) -> bool {
    if s.is_empty() || matches!(s, "~" | "null" | "Null" | "NULL") {
        return false;
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    let json_number = digits == "0"
        || (digits
            .as_bytes()
            .first()
            .is_some_and(|b| (b'1'..=b'9').contains(b))
            && digits.bytes().all(|b| b.is_ascii_digit()));
    !json_number && yaml11_scalar(s).is_some()
}

fn quoted_if_misread(s: &str) -> String {
    if misread_by_yaml11(s) {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

/// A `|`/`>` block scalar header: its content lines are text, whatever they look like.
fn opens_block(value: &str) -> bool {
    value.strip_prefix(['|', '>']).is_some_and(|rest| {
        rest.chars()
            .all(|c| matches!(c, '-' | '+') || c.is_ascii_digit())
    })
}

fn quote_yaml11_scalars(yaml: &str) -> String {
    let mut out = String::with_capacity(yaml.len());
    // The indent of the line that opened a block scalar; deeper lines are its content.
    let mut block: Option<usize> = None;
    for line in yaml.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some(opened_at) = block {
            if trimmed.is_empty() || indent > opened_at {
                out.push_str(line);
                out.push('\n');
                continue;
            }
            block = None;
        }
        let (prefix, rest) = match trimmed.strip_prefix("- ") {
            Some(rest) => ("- ", rest),
            None => ("", trimmed),
        };
        let rest = rest.trim_end();
        out.push_str(&line[..indent]);
        out.push_str(prefix);
        if let Some((key, value)) = rest.split_once(": ") {
            out.push_str(&quoted_if_misread(key));
            out.push_str(": ");
            out.push_str(&quoted_if_misread(value));
            if opens_block(value) {
                block = Some(indent);
            }
        } else if let Some(key) = rest.strip_suffix(':') {
            out.push_str(&quoted_if_misread(key));
            out.push(':');
        } else {
            out.push_str(&quoted_if_misread(rest));
            if opens_block(rest) {
                block = Some(indent);
            }
        }
        out.push('\n');
    }
    out
}

/// What a YAML 1.1 reader makes of a plain scalar that is not a float, or `None` when it is a
/// string there too. Only plain scalars belong here: a quoted `"53:53"` is text to every reader.
pub fn yaml11_scalar(s: &str) -> Option<Value> {
    match s {
        "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => return Some(Value::Bool(true)),
        "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => return Some(Value::Bool(false)),
        "~" | "null" | "Null" | "NULL" | "" => return Some(Value::Null),
        _ => {}
    }
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let magnitude: i64 = if let Some(hex) = digits.strip_prefix("0x") {
        i64::from_str_radix(&hex.replace('_', ""), 16).ok()?
    } else if let Some(bin) = digits.strip_prefix("0b") {
        i64::from_str_radix(&bin.replace('_', ""), 2).ok()?
    } else if digits.contains(':') {
        // Sexagesimal: `53:53` is 53 * 60 + 53; each later part is 0..59.
        let mut parts = digits.split(':');
        let first = parts.next()?;
        if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit() || b == b'_') {
            return None;
        }
        let mut n: i64 = first.replace('_', "").parse().ok()?;
        for part in parts {
            let v: i64 = match part {
                "" => return None,
                _ if part.len() > 2 || !part.bytes().all(|b| b.is_ascii_digit()) => return None,
                _ => part.parse().ok()?,
            };
            if v > 59 {
                return None;
            }
            n = n.checked_mul(60)?.checked_add(v)?;
        }
        n
    } else if digits.len() > 1
        && digits.starts_with('0')
        && digits
            .bytes()
            .all(|b| (b'0'..=b'7').contains(&b) || b == b'_')
    {
        i64::from_str_radix(&digits.replace('_', ""), 8).ok()?
    } else if digits == "0"
        || (digits.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit() || b == b'_'))
    {
        // serde already turned a plain decimal into a number; this is one with `_` separators.
        // `08` is neither octal nor decimal to YAML 1.1: text.
        digits.replace('_', "").parse().ok()?
    } else {
        return None;
    };
    Some(Value::from(if negative { -magnitude } else { magnitude }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml11_lookalikes_are_quoted() {
        let v = serde_json::json!({"enum": ["ON", "OFF", "yes", "n", "LZ4", "1_000", "true"], "sync": "ON", "text": "ON or OFF"});
        let yaml = to_string(&v).unwrap();
        for quoted in [
            "- \"ON\"",
            "- \"OFF\"",
            "- \"yes\"",
            "- \"n\"",
            "- \"1_000\"",
            "sync: \"ON\"",
        ] {
            assert!(yaml.contains(quoted), "{yaml}");
        }
        assert!(
            yaml.contains("- LZ4\n")
                && yaml.contains("- 'true'\n")
                && yaml.contains("text: ON or OFF\n"),
            "{yaml}"
        );
        let back: serde_json::Value = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn what_a_yaml11_reader_misreads_is_quoted_and_block_scalars_are_left_alone() {
        let v = serde_json::json!({
            "services": {"w": {
                "ports": ["53:53", "8080:80", "53:53/udp"],
                "environment": {"MODE": "0755", "HEX": "0x1f", "on": "yes", "COUNT": 12, "ZERO": 0},
                "command": "echo on\nyes\n53:53\n",
            }},
            "x-list": [0, 1024, "1_000"],
        });
        let yaml = to_string(&v).unwrap();
        for quoted in [
            "- \"53:53\"",
            "- 8080:80",
            "- 53:53/udp",
            "MODE: '0755'",
            "HEX: '0x1f'",
            "\"on\": \"yes\"",
            "COUNT: 12",
            "ZERO: 0",
            "- 0\n",
            "- 1024\n",
            "- \"1_000\"",
        ] {
            assert!(yaml.contains(quoted), "{quoted:?} missing in\n{yaml}");
        }
        // The block scalar's lines are text and stay as serde wrote them.
        assert!(yaml.contains("command: |\n"), "{yaml}");
        assert!(
            yaml.contains("\n      echo on\n      yes\n      53:53\n"),
            "{yaml}"
        );
        // serde reads it back unchanged, and so does the box's YAML 1.1 reader.
        let back: serde_json::Value = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, v);
        assert_eq!(read_yaml11(&yaml).unwrap(), v);
    }

    #[test]
    fn a_compose_is_read_as_pyyaml_reads_it() {
        let text = "x-common: &common\n  restart: unless-stopped\n  on: yes\nservices:\n  dns:\n    <<: *common\n    restart: always\n    ports: [53:53, \"53:53/udp\", '8080:80']\n    mode: 0755\n    hex: 0x1f\n    ratio: 1.5\n    big: 1_000.5\n    version: !!str 1.10\n    text: |\n      yes\n      53:53\n    none: ~\n    inf: .inf\n";
        let v = read_yaml11(text).unwrap();
        let dns = &v["services"]["dns"];
        assert_eq!(
            dns["restart"], "always",
            "the mapping's own key wins over the merge"
        );
        assert_eq!(
            dns["true"], true,
            "a boolean key is spelled as Python's json writes it"
        );
        assert_eq!(
            dns["ports"],
            serde_json::json!([3233, "53:53/udp", "8080:80"])
        );
        assert_eq!(dns["mode"], 493);
        assert_eq!(dns["hex"], 31);
        assert_eq!(dns["ratio"], 1.5);
        assert_eq!(dns["big"], 1000.5);
        assert_eq!(dns["version"], "1.10");
        assert_eq!(dns["text"], "yes\n53:53\n");
        assert_eq!(dns["none"], serde_json::Value::Null);
        assert_eq!(dns["inf"], ".inf", "no JSON spelling: text");
        assert_eq!(v["x-common"]["restart"], "unless-stopped");
        assert_eq!(yaml11_scalar("1:60"), None, "a sexagesimal part is 0..59");
        assert_eq!(yaml11_scalar("08"), None, "not octal, not decimal: text");
        assert_eq!(yaml11_scalar("-0x1f"), Some(serde_json::json!(-31)));
        assert!(read_yaml11("a: [").is_none(), "not YAML");
        assert_eq!(read_yaml11(""), Some(serde_json::Value::Null));
    }
}
