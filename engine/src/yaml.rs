//! YAML the way dbt reads it.
//!
//! dbt's parser follows YAML 1.1, where a bare `no` means false and a bare `010` means 8. Newer parsers
//! leave those as text. Then `enabled: no` would leave a model on, and `accepted_values: [yes, no]`
//! would pass here and fail in dbt.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use saphyr_parser::{Event, Parser, ScalarStyle, Tag};
use serde_json::{Map, Number, Value as Json};

/// More than any project needs. It stops files that repeat parts of themselves into the billions.
const MAX_VALUES: usize = 2_000_000;
const MAX_DEPTH: usize = 200;

/// A list or mapping that isn't finished yet, with the number of its anchor (0 for none).
enum Open {
    List(usize, Vec<Json>),
    Map(usize, Map<String, Json>, Option<Key>, Vec<Json>),
}

enum Key {
    Name(String),
    /// "<<", which copies in the settings of another mapping.
    Merge,
}

pub fn parse(text: &str) -> Result<Json> {
    let mut open: Vec<Open> = Vec::new();
    let mut anchors: HashMap<usize, Json> = HashMap::new();
    let (mut result, mut documents, mut total) = (Json::Null, 0, 0);
    // A byte order mark is allowed, but the parser counts it as text.
    for event in Parser::new_from_str(text.trim_start_matches('\u{feff}')) {
        let (event, _) = event?;
        if open.len() > MAX_DEPTH {
            bail!("lists and mappings are nested too deeply");
        }
        let (anchor, value) = match event {
            Event::DocumentStart(_) => {
                documents += 1;
                if documents > 1 {
                    bail!("a file can only hold one YAML document");
                }
                continue;
            }
            Event::SequenceStart(anchor, _) => {
                open.push(Open::List(anchor, Vec::new()));
                continue;
            }
            Event::MappingStart(anchor, _) => {
                open.push(Open::Map(anchor, Map::new(), None, Vec::new()));
                continue;
            }
            Event::Scalar(text, style, anchor, tag) => {
                let plain = style == ScalarStyle::Plain && !tag.as_deref().is_some_and(is_text);
                if let Some(Open::Map(_, _, key @ None, _)) = open.last_mut() {
                    *key = Some(if plain && text == "<<" { Key::Merge } else { Key::Name(text.into_owned()) });
                    continue;
                }
                (anchor, if plain { plain_value(&text) } else { Json::String(text.into_owned()) })
            }
            Event::Alias(anchor) => {
                let value = anchors.get(&anchor).context("an alias (*) needs a finished anchor (&) before it")?;
                total += size(value);
                if total > MAX_VALUES {
                    bail!("this file repeats itself too often");
                }
                (0, value.clone())
            }
            Event::SequenceEnd => match open.pop() {
                Some(Open::List(anchor, list)) => (anchor, Json::Array(list)),
                _ => bail!("a list ends where none began"),
            },
            Event::MappingEnd => match open.pop() {
                Some(Open::Map(anchor, mut map, _, merges)) => {
                    // A mapping's own settings win, and so does the first of several merges.
                    for (key, value) in merges.into_iter().filter_map(|m| if let Json::Object(m) = m { Some(m) } else { None }).flatten() {
                        map.entry(key).or_insert(value);
                    }
                    (anchor, Json::Object(map))
                }
                _ => bail!("a mapping ends where none began"),
            },
            _ => continue,
        };
        total += 1;
        if anchor > 0 {
            anchors.insert(anchor, value.clone());
        }
        match open.last_mut() {
            None => result = value,
            Some(Open::List(_, list)) => list.push(value),
            Some(Open::Map(_, map, key, merges)) => match (key.take(), value) {
                (Some(Key::Name(name)), value) => drop(map.insert(name, value)),
                (Some(Key::Merge), Json::Array(list)) => merges.extend(list),
                (Some(Key::Merge), value) => merges.push(value),
                (None, _) => bail!("only text can be the name of a setting"),
            },
        }
    }
    Ok(result)
}

fn is_text(tag: &Tag) -> bool {
    tag.suffix == "str"
}

fn size(value: &Json) -> usize {
    match value {
        Json::Array(list) => 1 + list.iter().map(size).sum::<usize>(),
        Json::Object(map) => 1 + map.values().map(size).sum::<usize>(),
        _ => 1,
    }
}

fn plain_value(text: &str) -> Json {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Json::Null,
        "true" | "True" | "TRUE" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => true.into(),
        "false" | "False" | "FALSE" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => false.into(),
        _ => whole(text).map(Json::from).or_else(|| fraction(text).map(Json::Number)).unwrap_or_else(|| text.into()),
    }
}

/// 12, 1_000, 0x1F, 0b101, 017 (which is 15) and 1:30 (which is 90).
fn whole(text: &str) -> Option<i64> {
    let (sign, digits) = signed(text);
    if !digits.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let clean = digits.replace('_', "");
    let value = if let Some(hex) = clean.strip_prefix("0x") {
        i64::from_str_radix(hex, 16).ok()?
    } else if let Some(binary) = clean.strip_prefix("0b") {
        i64::from_str_radix(binary, 2).ok()?
    } else if clean.len() > 1 && clean.starts_with('0') {
        i64::from_str_radix(&clean, 8).ok()?
    } else if let Some((first, rest)) = clean.split_once(':') {
        rest.split(':').try_fold(first.parse::<i64>().ok()?, |sum, part| {
            let small = matches!(part.len(), 1 | 2) && part.bytes().all(|b| b.is_ascii_digit());
            let part = part.parse::<i64>().ok().filter(|n| small && *n < 60)?;
            sum.checked_mul(60)?.checked_add(part)
        })?
    } else {
        clean.parse().ok()?
    };
    Some(sign * value)
}

/// 1.5, .5 and 1.5e+3. An exponent needs both a dot and a sign, so 1e3 is text.
fn fraction(text: &str) -> Option<Number> {
    let (sign, rest) = signed(text);
    let (mantissa, exponent) = rest.split_once(['e', 'E']).map_or((rest, None), |(m, e)| (m, Some(e)));
    let (before, after) = mantissa.split_once('.')?;
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit() || b == b'_');
    let starts = |part: &str| part.starts_with(|c: char| c.is_ascii_digit());
    let shaped = digits(before) && digits(after) && (starts(before) || before.is_empty() && starts(after) && rest == text);
    let scaled = exponent
        .is_none_or(|e| e.strip_prefix(['+', '-']).is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())));
    if !shaped || !scaled {
        return None;
    }
    Number::from_f64(sign as f64 * rest.replace('_', "").parse::<f64>().ok()?)
}

fn signed(text: &str) -> (i64, &str) {
    match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What PyYAML makes of these.
    #[test]
    fn bare_values_mean_what_they_mean_in_dbt() {
        let cases = [
            ("yes", json!(true)),
            ("No", json!(false)),
            ("on", json!(true)),
            ("OFF", json!(false)),
            ("y", json!("y")),
            ("n", json!("n")),
            ("true", json!(true)),
            ("TRUE", json!(true)),
            ("tRue", json!("tRue")),
            ("null", json!(null)),
            ("~", json!(null)),
            ("", json!(null)),
            ("007", json!(7)),
            ("010", json!(8)),
            ("089", json!("089")),
            ("08", json!("08")),
            ("0x1F", json!(31)),
            ("0b101", json!(5)),
            ("1_000", json!(1000)),
            ("-12", json!(-12)),
            ("+12", json!(12)),
            ("0", json!(0)),
            ("00", json!(0)),
            ("1:30", json!(90)),
            ("1:30:15", json!(5415)),
            ("1:99", json!("1:99")),
            ("01:30", json!("01:30")),
            ("12:5", json!(725)),
            ("1.5", json!(1.5)),
            (".5", json!(0.5)),
            ("-.5", json!("-.5")),
            ("+1.5", json!(1.5)),
            ("1.", json!(1.0)),
            ("1e3", json!("1e3")),
            ("1.0e3", json!("1.0e3")),
            ("1.5e+3", json!(1500.0)),
            ("1.5e-2", json!(0.015)),
            ("1_0.5", json!(10.5)),
            ("1.2.3", json!("1.2.3")),
            ("1..2", json!("1..2")),
            (".", json!(".")),
            ("2024-01", json!("2024-01")),
            ("v1", json!("v1")),
            ("0x", json!("0x")),
            ("0b", json!("0b")),
            ("_1", json!("_1")),
            ("1a", json!("1a")),
            ("0o17", json!("0o17")),
            ("1__0", json!(10)),
            ("-0x10", json!(-16)),
            ("-010", json!(-8)),
            ("+.5", json!("+.5")),
        ];
        for (text, expected) in cases {
            assert_eq!(parse(&format!("a: {text}")).unwrap()["a"], expected, "{text:?}");
            if !text.is_empty() {
                assert_eq!(parse(&format!("['{text}']")).unwrap(), json!([text]));
            }
        }
        assert_eq!(parse("a: !!str no").unwrap(), json!({"a": "no"}));
        assert_eq!(parse("on: |\n  no\n").unwrap(), json!({"on": "no\n"}));
    }

    #[test]
    fn settings_can_be_copied_from_elsewhere_in_the_file() {
        let text = "x: &x {a: 1, b: 1}\ny: &y {b: 2, c: 2}\none: {<<: *x, a: 9}\ntwo: {<<: [*x, *y], d: *x}\nlist: [*y]\n";
        let yaml = parse(text).unwrap();
        assert_eq!(yaml["one"], json!({"a": 9, "b": 1}));
        assert_eq!(yaml["two"], json!({"a": 1, "b": 1, "c": 2, "d": {"a": 1, "b": 1}}));
        assert_eq!(yaml["list"], json!([{"b": 2, "c": 2}]));
    }

    #[test]
    fn broken_files_are_errors() {
        for text in ["a: [", "a: *nowhere", "---\na: 1\n---\nb: 2\n", "? [1, 2]\n: x\n", "a: b: c"] {
            assert!(parse(text).is_err(), "{text:?}");
        }
        assert_eq!(parse("").unwrap(), json!(null));
        assert_eq!(parse("# nothing\n").unwrap(), json!(null));
        let mut laughs = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for i in 1..12 {
            laughs += &format!("a{i}: &a{i} [{}]\n", vec![format!("*a{}", i - 1); 10].join(", "));
        }
        assert!(parse(&laughs).unwrap_err().to_string().contains("repeats itself"));
        assert!(parse(&format!("{}{}", "[".repeat(100_000), "]".repeat(100_000))).is_err());
    }
}
