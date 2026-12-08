//! YAML for `kubectl`: serde writes YAML 1.2, where only `true`/`false` are booleans, but the
//! Kubernetes tooling reads YAML 1.1, where `ON`, `yes`, `n` and friends are booleans too and
//! `1_000` is a number. ZFS enums are full of `ON`/`OFF`, so every such scalar is quoted.

use serde::Serialize;

const YAML11_BOOLEANS: &[&str] = &[
    "y", "Y", "yes", "Yes", "YES", "n", "N", "no", "No", "NO", "on", "On", "ON", "off", "Off",
    "OFF",
];

/// Serialize as one YAML document, quoting scalars a YAML 1.1 reader would not take as strings.
pub fn to_string<T: Serialize>(value: &T) -> Result<String, serde_yaml_ng::Error> {
    Ok(quote_yaml11_scalars(&serde_yaml_ng::to_string(value)?))
}

fn looks_like_yaml11_number(s: &str) -> bool {
    s.contains('_')
        && s.strip_prefix(['+', '-'])
            .unwrap_or(s)
            .chars()
            .all(|c| c.is_ascii_digit() || c == '_' || c == '.')
        && s.chars().any(|c| c.is_ascii_digit())
}

fn quote_yaml11_scalars(yaml: &str) -> String {
    let mut out = String::with_capacity(yaml.len());
    for line in yaml.lines() {
        let trimmed = line.trim_start();
        let value = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.split_once(": ").map(|(_, v)| v))
            .map(str::trim_end);
        match value {
            Some(v) if YAML11_BOOLEANS.contains(&v) || looks_like_yaml11_number(v) => {
                let head = &line[..line.trim_end().len() - v.len()];
                out.push_str(head);
                out.push('"');
                out.push_str(v);
                out.push('"');
            }
            _ => out.push_str(line),
        }
        out.push('\n');
    }
    out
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
}
