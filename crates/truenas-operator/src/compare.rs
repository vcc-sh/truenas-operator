//! Desired against observed, on JSON, so one implementation serves every kind. Only the fields
//! `desired` carries are compared: whatever else the box reports (ids, counters, derived
//! values) is never drift.

use serde_json::Value;

use crate::kind::{Kind, Mode, Normalizer};

/// How a kind's fields compare. Pointers are JSON pointers under `forProvider`; a pointer
/// matches itself and everything beneath it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rules<'a> {
    /// Never compared: fields the box does not report back.
    pub ignore: &'a [&'a str],
    /// Write-only fields; compared only through their effect, never by value.
    pub secrets: &'a [&'a str],
    /// Lists the box stores as sets.
    pub unordered: &'a [&'a str],
    /// Modes other than [`Mode::Plain`].
    pub compare: &'a [(&'a str, Mode)],
}

impl Rules<'static> {
    pub const fn for_kind<K: Kind>() -> Self {
        Self {
            ignore: K::IGNORE,
            secrets: K::SECRET_BODY,
            unordered: K::UNORDERED,
            compare: K::COMPARE,
        }
    }
}

impl Rules<'_> {
    fn covers(rule: &str, pointer: &str) -> bool {
        pointer == rule
            || pointer
                .strip_prefix(rule)
                .is_some_and(|rest| rest.starts_with('/'))
    }

    fn ignored(&self, pointer: &str) -> bool {
        self.ignore
            .iter()
            .chain(self.secrets)
            .any(|r| Self::covers(r, pointer))
    }

    fn unordered(&self, pointer: &str) -> bool {
        self.unordered.contains(&pointer)
    }

    /// The mode of the exact pointer, else of its nearest ancestor with one, else plain.
    fn mode(&self, pointer: &str) -> Mode {
        self.compare
            .iter()
            .filter(|(r, _)| Self::covers(r, pointer))
            .max_by_key(|(r, _)| r.len())
            .map_or(Mode::Plain, |(_, m)| *m)
    }
}

/// Pointers of the fields in `desired` the box does not match, in `desired`'s order.
pub fn diff(desired: &Value, observed: &Value, rules: &Rules) -> Vec<String> {
    let mut out = Vec::new();
    diff_into(desired, observed, String::new(), rules, &mut out);
    out
}

fn diff_into(
    desired: &Value,
    observed: &Value,
    pointer: String,
    rules: &Rules,
    out: &mut Vec<String>,
) {
    if rules.ignored(&pointer) {
        return;
    }
    let matches = match rules.mode(&pointer) {
        // A hand-written comparator decides elsewhere.
        Mode::Custom => true,
        Mode::ZfsProperty => zfs_property_matches(desired, observed),
        Mode::IdOf => equal_lists_or_leaves(desired, &id_of(observed), rules.unordered(&pointer)),
        Mode::Normalized(n) => equal_lists_or_leaves(
            &normalize(desired, n),
            &normalize(observed, n),
            rules.unordered(&pointer),
        ),
        Mode::Plain => match (desired, observed) {
            (Value::Object(want), Value::Object(have)) => {
                for (key, d) in want {
                    let child = child_pointer(&pointer, key);
                    let observed = have
                        .get(key)
                        .filter(|v| !v.is_null())
                        .or_else(|| user_property(have, key))
                        .unwrap_or(&Value::Null);
                    diff_into(d, observed, child, rules, out);
                }
                return;
            }
            // Null means "unset", which is what an absent observed field is.
            (Value::Null, Value::Null) => true,
            _ => equal_lists_or_leaves(desired, observed, rules.unordered(&pointer)),
        },
    };
    if !matches {
        out.push(pointer);
    }
}

/// A ZFS property the entry reports only under `user_properties` (a dataset's `comments` is the
/// `org.freenas:description` user property: the top-level field stays null).
fn user_property<'a>(have: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a Value> {
    have.get("user_properties")?
        .get(key)
        .filter(|v| v.get("parsed").is_some() || v.get("source").is_some())
}

/// The desired value against an entry's `{parsed, value, rawvalue, source}`. `INHERIT` is
/// satisfied by an inherited or default property; otherwise the parsed value must match
/// (case-insensitively for strings: the box reports `lz4` for `LZ4`).
fn zfs_property_matches(desired: &Value, observed: &Value) -> bool {
    let Some(prop) = observed
        .as_object()
        .filter(|o| o.contains_key("parsed") || o.contains_key("source"))
    else {
        return equal_leaves(desired, observed);
    };
    let source = prop.get("source").and_then(Value::as_str).unwrap_or("");
    if desired
        .as_str()
        .is_some_and(|d| d.eq_ignore_ascii_case("INHERIT"))
    {
        return matches!(source, "INHERITED" | "DEFAULT" | "NONE");
    }
    let parsed = prop.get("parsed").unwrap_or(&Value::Null);
    let same = equal_leaves(desired, parsed)
        || prop.get("value").is_some_and(|v| equal_leaves(desired, v))
        || prop
            .get("rawvalue")
            .is_some_and(|v| equal_leaves(desired, v));
    same || match (desired.as_str(), parsed.as_str()) {
        (Some(d), Some(p)) => d.eq_ignore_ascii_case(p),
        (Some(d), None) => parsed
            .as_bool()
            .is_some_and(|b| d.eq_ignore_ascii_case(if b { "ON" } else { "OFF" })),
        _ => false,
    }
}

/// An object (or list of objects) reduced to its `id`.
fn id_of(observed: &Value) -> Value {
    match observed {
        Value::Object(o) => o.get("id").cloned().unwrap_or(Value::Null),
        Value::Array(items) => Value::Array(items.iter().map(id_of).collect()),
        other => other.clone(),
    }
}

fn normalize(value: &Value, normalizer: Normalizer) -> Value {
    match value {
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| normalize(v, normalizer)).collect())
        }
        Value::String(s) => match normalizer {
            Normalizer::Path => Value::String(normalize_path(s)),
            Normalizer::Casefold => Value::String(s.to_lowercase()),
            Normalizer::Size => parse_size(s).map_or_else(|| value.clone(), Value::from),
            Normalizer::San => Value::String(normalize_san(s)),
            Normalizer::DateTime => epoch_millis(value).map_or_else(|| value.clone(), Value::from),
        },
        Value::Object(_) if normalizer == Normalizer::DateTime => {
            epoch_millis(value).map_or_else(|| value.clone(), Value::from)
        }
        other => other.clone(),
    }
}

/// Either timestamp encoding to milliseconds; anything else stays as it is and compares plain.
fn epoch_millis(value: &Value) -> Option<i64> {
    serde_json::from_value::<truenas_api::datetime::DateTime>(value.clone())
        .ok()
        .map(|d| d.timestamp_millis())
}

fn normalize_san(s: &str) -> String {
    ["DNS:", "IP:", "email:", "URI:"]
        .iter()
        .find_map(|p| s.strip_prefix(p))
        .unwrap_or(s)
        .to_string()
}

fn normalize_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '/' && out.ends_with('/') {
            continue;
        }
        out.push(c);
    }
    while out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

/// `1G`, `512M`, `1.5T`, `2 GiB`, `1024k`, `100` to bytes, with binary units.
pub fn parse_size(s: &str) -> Option<u64> {
    let text = s.trim();
    let digits_end = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits_end);
    let number: f64 = number.parse().ok()?;
    let shift = match unit
        .trim()
        .trim_end_matches(['i', 'I', 'b', 'B'])
        .to_ascii_uppercase()
        .as_str()
    {
        "" => 0,
        "K" => 10,
        "M" => 20,
        "G" => 30,
        "T" => 40,
        "P" => 50,
        _ => return None,
    };
    let bytes = number * (1u64 << shift) as f64;
    (bytes.is_finite() && bytes >= 0.0 && bytes.fract() == 0.0).then_some(bytes as u64)
}

fn equal_lists_or_leaves(desired: &Value, observed: &Value, unordered: bool) -> bool {
    match (desired, observed) {
        (Value::Array(want), Value::Array(have)) => {
            if want.len() != have.len() {
                return false;
            }
            if unordered {
                // Every desired item matches a distinct observed one, by the same rule as an
                // ordered item (an object matches on the desired fields: the box adds defaults
                // such as a portal listener's `port`). The most specific desired items claim
                // theirs first, so `{ip}` cannot take the one `{ip, port}` needed.
                let mut used = vec![false; have.len()];
                let mut by_specificity: Vec<&Value> = want.iter().collect();
                by_specificity.sort_by_key(|d| {
                    std::cmp::Reverse(d.as_object().map_or(0, serde_json::Map::len))
                });
                by_specificity.into_iter().all(|d| {
                    have.iter().zip(used.iter_mut()).any(|(o, taken)| {
                        if !*taken && equal_lists_or_leaves(d, o, false) {
                            *taken = true;
                            true
                        } else {
                            false
                        }
                    })
                })
            } else {
                want.iter()
                    .zip(have)
                    .all(|(d, o)| equal_lists_or_leaves(d, o, false))
            }
        }
        (Value::Object(want), Value::Object(have)) => want.iter().all(|(k, d)| {
            have.get(k)
                .is_some_and(|o| equal_lists_or_leaves(d, o, false))
        }),
        _ => equal_leaves(desired, observed),
    }
}

/// Leaf equality where `1` and `1.0` are the same number.
fn equal_leaves(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// JSON pointer of `key` under `pointer`.
pub(crate) fn child_pointer(pointer: &str, key: &str) -> String {
    format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"))
}

/// The first segment of a pointer, unescaped.
fn top_level_key(pointer: &str) -> Option<String> {
    let first = pointer.strip_prefix('/')?.split('/').next()?;
    Some(first.replace("~1", "/").replace("~0", "~"))
}

/// The partial update body: every top-level field of `desired` a drift pointer falls under.
pub fn update_body(desired: &Value, drift: &[String]) -> Value {
    let mut body = serde_json::Map::new();
    if let Some(fields) = desired.as_object() {
        for pointer in drift {
            if let Some(key) = top_level_key(pointer)
                && let Some(v) = fields.get(&key)
            {
                body.entry(key).or_insert_with(|| v.clone());
            }
        }
    }
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn zfs(field: &'static str) -> Rules<'static> {
        mode(field, Mode::ZfsProperty)
    }

    fn mode(field: &'static str, m: Mode) -> Rules<'static> {
        let pointer: &'static str = Box::leak(format!("/{field}").into_boxed_str());
        let compare: &'static [(&'static str, Mode)] =
            Box::leak(vec![(pointer, m)].into_boxed_slice());
        Rules {
            compare,
            ..Rules::default()
        }
    }

    fn unordered(field: &'static str) -> Rules<'static> {
        let pointer: &'static str = Box::leak(format!("/{field}").into_boxed_str());
        let unordered: &'static [&'static str] = Box::leak(vec![pointer].into_boxed_slice());
        Rules {
            unordered,
            ..Rules::default()
        }
    }

    #[test]
    fn zfs_property_reported_under_user_properties_counts() {
        // A dataset's `comments` comes back null at the top level; the value is the
        // `org.freenas:description` user property the box lists under `user_properties`.
        let observed = json!({
            "comments": null,
            "user_properties": {"comments": {"parsed": "tnop", "value": "tnop", "source": "LOCAL"}}
        });
        assert!(diff(&json!({"comments": "tnop"}), &observed, &zfs("comments")).is_empty());
        assert_eq!(
            diff(&json!({"comments": "other"}), &observed, &zfs("comments")),
            ["/comments"]
        );
        assert!(
            diff(
                &json!({"comments": null}),
                &json!({"comments": null}),
                &zfs("comments")
            )
            .is_empty()
        );
    }

    #[test]
    fn zfs_property_compares_the_parsed_value() {
        let observed =
            json!({"compression": {"parsed": "lz4", "value": "LZ4", "source": "INHERITED"}});
        assert!(
            diff(
                &json!({"compression": "lz4"}),
                &observed,
                &zfs("compression")
            )
            .is_empty()
        );
        assert!(
            diff(
                &json!({"compression": "LZ4"}),
                &observed,
                &zfs("compression")
            )
            .is_empty()
        );
        assert_eq!(
            diff(
                &json!({"compression": "zstd"}),
                &observed,
                &zfs("compression")
            ),
            ["/compression"]
        );
    }

    #[test]
    fn inherit_matches_inherited_or_default() {
        let local = json!({"compression": {"parsed": "lz4", "source": "LOCAL"}});
        assert_eq!(
            diff(
                &json!({"compression": "INHERIT"}),
                &local,
                &zfs("compression")
            ),
            ["/compression"]
        );
        let def = json!({"compression": {"parsed": "lz4", "source": "DEFAULT"}});
        assert!(
            diff(
                &json!({"compression": "INHERIT"}),
                &def,
                &zfs("compression")
            )
            .is_empty()
        );
    }

    #[test]
    fn zfs_booleans_and_sizes_match_their_spellings() {
        let atime = json!({"atime": {"parsed": true, "value": "ON", "source": "LOCAL"}});
        assert!(diff(&json!({"atime": "ON"}), &atime, &zfs("atime")).is_empty());
        assert_eq!(
            diff(&json!({"atime": "OFF"}), &atime, &zfs("atime")),
            ["/atime"]
        );
        let quota = json!({"quota": {"parsed": 1073741824, "rawvalue": "1073741824", "value": "1G", "source": "LOCAL"}});
        assert!(diff(&json!({"quota": 1073741824}), &quota, &zfs("quota")).is_empty());
    }

    #[test]
    fn absent_fields_are_never_drift() {
        assert!(
            diff(
                &json!({}),
                &json!({"atime": {"parsed": true}}),
                &Rules::default()
            )
            .is_empty()
        );
        assert!(diff(&json!({"comments": null}), &json!({}), &Rules::default()).is_empty());
        assert_eq!(
            diff(&json!({"comments": "x"}), &json!({}), &Rules::default()),
            ["/comments"]
        );
    }

    #[test]
    fn id_of_compares_the_nested_id() {
        assert!(
            diff(
                &json!({"group": 41}),
                &json!({"group": {"id": 41, "bsdgrp_group": "media"}}),
                &mode("group", Mode::IdOf)
            )
            .is_empty()
        );
        assert_eq!(
            diff(
                &json!({"group": 7}),
                &json!({"group": {"id": 41}}),
                &mode("group", Mode::IdOf)
            ),
            ["/group"]
        );
    }

    #[test]
    fn san_entries_match_without_their_type_prefix() {
        // `certificate.query` returns `DNS:host` for a `san` of `host`; a user may write either.
        let desired = json!({ "san": ["tnop.example.test", "IP:192.0.2.10"] });
        let observed = json!({ "san": ["DNS:tnop.example.test", "IP:192.0.2.10"] });
        let m = mode("san", Mode::Normalized(Normalizer::San));
        assert!(diff(&desired, &observed, &m).is_empty());
        let other = json!({ "san": ["DNS:other.example.test", "IP:192.0.2.10"] });
        assert_eq!(diff(&desired, &other, &m), vec!["/san".to_string()]);
    }

    #[test]
    fn unordered_object_items_match_on_the_desired_fields() {
        // `iscsi.portal.create` takes `listen: [{ip}]` and the entry adds `port` to each item.
        let desired = json!({"listen": [{"ip": "0.0.0.0"}, {"ip": "::"}]});
        let observed =
            json!({"listen": [{"ip": "::", "port": 3260}, {"ip": "0.0.0.0", "port": 3260}]});
        assert!(diff(&desired, &observed, &unordered("listen")).is_empty());
        let other =
            json!({"listen": [{"ip": "::", "port": 3260}, {"ip": "10.0.0.1", "port": 3260}]});
        assert_eq!(diff(&desired, &other, &unordered("listen")), ["/listen"]);
        // A desired item may match only one observed item: two of the same want two.
        let doubled = json!({"listen": [{"ip": "::"}, {"ip": "::"}]});
        assert_eq!(diff(&doubled, &observed, &unordered("listen")), ["/listen"]);
        // A less specific item must not claim the one observed item a more specific one needs.
        let mixed = json!({"listen": [{"ip": "0.0.0.0"}, {"ip": "0.0.0.0", "port": 3261}]});
        let two_ports =
            json!({"listen": [{"ip": "0.0.0.0", "port": 3261}, {"ip": "0.0.0.0", "port": 3260}]});
        assert!(diff(&mixed, &two_ports, &unordered("listen")).is_empty());
    }

    #[test]
    fn timestamps_compare_across_both_encodings() {
        let m = mode("expires_at", Mode::Normalized(Normalizer::DateTime));
        let desired = json!({"expires_at": "2027-01-01T00:00:00Z"});
        assert!(
            diff(
                &desired,
                &json!({"expires_at": {"$date": 1_798_761_600_000i64}}),
                &m
            )
            .is_empty()
        );
        assert!(
            diff(
                &desired,
                &json!({"expires_at": "2027-01-01T01:00:00+01:00"}),
                &m
            )
            .is_empty()
        );
        assert_eq!(
            diff(
                &desired,
                &json!({"expires_at": {"$date": 1_798_761_600_001i64}}),
                &m
            ),
            ["/expires_at"]
        );
        // Null (no expiry) on both sides is in sync; a string that is not a timestamp compares plain.
        assert!(
            diff(
                &json!({"expires_at": null}),
                &json!({"expires_at": null}),
                &m
            )
            .is_empty()
        );
        assert_eq!(
            diff(
                &json!({"expires_at": "never"}),
                &json!({"expires_at": null}),
                &m
            ),
            ["/expires_at"]
        );
    }

    #[test]
    fn unordered_lists_compare_as_sets() {
        assert!(
            diff(
                &json!({"groups": [2, 1]}),
                &json!({"groups": [1, 2]}),
                &unordered("groups")
            )
            .is_empty()
        );
        assert_eq!(
            diff(
                &json!({"groups": [2, 1]}),
                &json!({"groups": [1, 2]}),
                &Rules::default()
            ),
            ["/groups"]
        );
        assert_eq!(
            diff(
                &json!({"groups": [1]}),
                &json!({"groups": [1, 2]}),
                &unordered("groups")
            ),
            ["/groups"]
        );
    }

    #[test]
    fn sizes_normalise_to_bytes() {
        assert!(
            diff(
                &json!({"quota": "1G"}),
                &json!({"quota": 1073741824}),
                &mode("quota", Mode::Normalized(Normalizer::Size))
            )
            .is_empty()
        );
        assert_eq!(parse_size("512M"), Some(512 << 20));
        assert_eq!(parse_size("1.5T"), Some(3 << 39));
        assert_eq!(parse_size("2 GiB"), Some(2 << 30));
        assert_eq!(parse_size("100"), Some(100));
        assert_eq!(parse_size("lots"), None);
    }

    #[test]
    fn paths_and_case_normalise() {
        assert!(
            diff(
                &json!({"path": "/mnt/tank//media/"}),
                &json!({"path": "/mnt/tank/media"}),
                &mode("path", Mode::Normalized(Normalizer::Path))
            )
            .is_empty()
        );
        assert!(
            diff(
                &json!({"name": "Media"}),
                &json!({"name": "media"}),
                &mode("name", Mode::Normalized(Normalizer::Casefold))
            )
            .is_empty()
        );
        assert_eq!(normalize_path("/"), "/");
    }

    #[test]
    fn ignored_and_secret_fields_are_skipped_with_their_children() {
        let rules = Rules {
            ignore: &["/encryption_options"],
            secrets: &["/password"],
            ..Rules::default()
        };
        let desired =
            json!({"password": "x", "encryption_options": {"algorithm": "AES"}, "name": "a"});
        assert_eq!(diff(&desired, &json!({"name": "b"}), &rules), ["/name"]);
    }

    #[test]
    fn nested_objects_report_the_leaf() {
        let desired = json!({"a": 1, "b": {"c": 2, "d": [1, 2]}});
        assert_eq!(
            diff(
                &desired,
                &json!({"a": 1, "b": {"c": 3, "d": [1, 2]}}),
                &Rules::default()
            ),
            ["/b/c"]
        );
        assert_eq!(
            diff(&json!({"a": 1.0}), &json!({"a": 1}), &Rules::default()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn update_body_holds_only_the_drifted_top_level_fields() {
        assert_eq!(
            update_body(&json!({"a": 1, "b": {"c": 2, "d": 3}}), &["/b/c".into()]),
            json!({"b": {"c": 2, "d": 3}})
        );
        assert_eq!(
            update_body(&json!({"a": 1}), &["/a".into(), "/a".into(), "/zz".into()]),
            json!({"a": 1})
        );
    }

    #[test]
    fn kind_rules_carry_the_generated_tables() {
        let rules = Rules::for_kind::<crate::kinds::User>();
        assert!(rules.secrets.contains(&"/password"));
        assert_eq!(rules.mode("/group"), Mode::IdOf);
        assert_eq!(rules.mode("/group/id"), Mode::IdOf);
        assert_eq!(rules.mode("/username"), Mode::Plain);
        assert!(rules.unordered("/groups"));
    }
}
