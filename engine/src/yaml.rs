//! YAML the way dbt reads it.
//!
//! dbt's parser follows YAML 1.1, where a bare `no` means false and a bare `010` means 8. Newer parsers
//! leave those as text. Then `enabled: no` would leave a model on, and `accepted_values: [yes, no]`
//! would pass here and fail in dbt.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use saphyr_parser::{Event, Parser, ScalarStyle, Tag};
use serde_json::{Map, Number, Value as Json};

/// Roughly how many bytes a file may add by repeating parts of itself. More than any project needs.
const MAX_REPEATED: usize = 100_000_000;
const MAX_DEPTH: usize = 200;
const TOO_OFTEN: &str = "this file repeats itself too often";
const TOO_DEEP: &str = "lists and mappings are nested too deeply";
/// How many times it moves a line before it gives up on a file, and how far at once. Every one of them takes another look at all of it.
const MAX_MOVED: usize = 1000;
const MAX_STEP: usize = 200;

/// A list or mapping that isn't finished yet, with the number of its anchor (0 for none).
enum Open {
    List(usize, Vec<Json>),
    Map(usize, Map<String, Json>, Option<Key>, Vec<Map<String, Json>>),
}

enum Key {
    Name(String),
    /// "<<", which copies in the settings of another mapping.
    Merge,
}

pub fn parse(text: &str) -> Result<Json> {
    // A byte order mark is allowed, but the parser counts it as text.
    let text = text.trim_start_matches('\u{feff}');
    build(text).or_else(|_| build(&loosened(text, MAX_MOVED)?.0))
}

/// A file the way the parser can read it, and where in the file every letter of that is. Between brackets, dbt doesn't look at how far a
/// line is indented. This parser does, so there a line gets more spaces when it needs them:
///
/// ```yaml
/// values: [
///   'placed'
/// ]
/// ```
pub fn readable(text: &str) -> Option<(String, Vec<usize>)> {
    let skip = text.len() - text.trim_start_matches('\u{feff}').len();
    let (text, places) = loosened(&text[skip..], MAX_MOVED).ok()?;
    Some((text, places.into_iter().map(|at| skip + at).collect()))
}

fn loosened(text: &str, most: usize) -> Result<(String, Vec<usize>)> {
    let mut places: Vec<usize> = text.char_indices().map(|(at, _)| at).chain([text.len()]).collect();
    let deepest = text.lines().map(|line| line.len() - line.trim_start_matches(' ').len()).max().unwrap_or(0) + 1;
    // Someone can have put a million spaces in front of one. When this isn't enough, the same line moves once more.
    let deepest = deepest.min(MAX_STEP);
    let (mut text, mut moved) = (text.to_string(), 0);
    loop {
        let Some(error) = Parser::new_from_str(&text).find_map(Result::err) else { return Ok((text, places)) };
        // Outside of brackets, less indentation is the end of something, and never wrong by itself.
        let is_loose = ["invalid indentation", "invalid indentation in flow construct"].contains(&error.info());
        if !is_loose && moved == 0 {
            return Err(error.into());
        }
        if !is_loose || moved == most {
            bail!("{} at line {}", error.info(), error.marker().line());
        }
        let line = error.marker().index() - error.marker().col();
        let (at, _) = text.char_indices().nth(line).context("a line that isn't there")?;
        text.insert_str(at, &" ".repeat(deepest));
        places.splice(line..line, vec![places[line]; deepest]);
        moved += 1;
    }
}

fn build(text: &str) -> Result<Json> {
    let mut open: Vec<Open> = Vec::new();
    let mut anchors: HashMap<usize, Json> = HashMap::new();
    let (mut result, mut documents, mut repeated) = (Json::Null, 0, 0);
    for event in Parser::new_from_str(text) {
        let (event, _) = event?;
        if open.len() > MAX_DEPTH {
            bail!(TOO_DEEP);
        }
        let (anchor, value) = match event {
            Event::DocumentStart(_) => {
                documents += 1;
                if documents > 1 {
                    bail!("a file can only hold one YAML document");
                }
                continue;
            }
            Event::SequenceStart(anchor, tag) => {
                expect(tag.as_deref(), "seq")?;
                open.push(Open::List(anchor, Vec::new()));
                continue;
            }
            Event::MappingStart(anchor, tag) => {
                expect(tag.as_deref(), "map")?;
                open.push(Open::Map(anchor, Map::new(), None, Vec::new()));
                continue;
            }
            Event::Scalar(text, style, anchor, tag) => {
                let plain = style == ScalarStyle::Plain;
                let value = match tag.as_deref().filter(|tag| !says_nothing(tag)) {
                    Some(tag) => tagged(&text, tag)?,
                    None if plain => plain_value(&text),
                    None => Json::String(text.clone().into_owned()),
                };
                if let Some(Open::Map(_, _, key @ None, _)) = open.last_mut() {
                    let merge = plain && tag.is_none() && text == "<<";
                    if merge && anchor > 0 {
                        bail!("<<: can't have an anchor (&)");
                    }
                    *key = Some(if merge { Key::Merge } else { Key::Name(text.into_owned()) });
                    if anchor > 0 {
                        anchors.insert(anchor, value);
                    }
                    continue;
                }
                (anchor, value)
            }
            Event::Alias(anchor) => {
                let value = anchors.get(&anchor).context("an alias (*) needs a finished anchor (&) before it")?;
                let (size, depth) = measure(value);
                repeated += size;
                if repeated > MAX_REPEATED {
                    bail!(TOO_OFTEN);
                }
                if let (Some(Open::Map(_, _, key @ None, _)), Json::String(name)) = (open.last_mut(), value) {
                    *key = Some(Key::Name(name.clone()));
                    continue;
                }
                if open.len() + depth > MAX_DEPTH {
                    bail!(TOO_DEEP);
                }
                (0, value.clone())
            }
            Event::SequenceEnd => match open.pop() {
                Some(Open::List(anchor, list)) => (anchor, Json::Array(list)),
                _ => bail!("a list ends where none began"),
            },
            Event::MappingEnd => match open.pop() {
                Some(Open::Map(anchor, own, _, merges)) => {
                    // The last merge wins from the ones before it, and the mapping's own settings from all.
                    let mut map = Map::new();
                    merges.into_iter().chain([own]).for_each(|part| map.extend(part));
                    (anchor, Json::Object(map))
                }
                _ => bail!("a mapping ends where none began"),
            },
            _ => continue,
        };
        if anchor > 0 {
            repeated += measure(&value).0;
            if repeated > MAX_REPEATED {
                bail!(TOO_OFTEN);
            }
            anchors.insert(anchor, value.clone());
        }
        match open.last_mut() {
            None => result = value,
            Some(Open::List(_, list)) => list.push(value),
            Some(Open::Map(_, map, key, merges)) => match (key.take(), value) {
                (Some(Key::Name(name)), value) => drop(map.insert(name, value)),
                // In a list it's the first one that wins.
                (Some(Key::Merge), Json::Array(list)) => {
                    for value in list.into_iter().rev() {
                        merges.push(mapping(value)?);
                    }
                }
                (Some(Key::Merge), value) => merges.push(mapping(value)?),
                (None, _) => bail!("only text can be the name of a setting"),
            },
        }
    }
    Ok(result)
}

fn mapping(value: Json) -> Result<Map<String, Json>> {
    match value {
        Json::Object(map) => Ok(map),
        _ => bail!("<<: needs a mapping, or a list of them"),
    }
}

/// A lone "!" is allowed and changes nothing.
fn says_nothing(tag: &Tag) -> bool {
    tag.handle.is_empty() && tag.suffix == "!"
}

/// Lists and mappings can only be tagged as what they are.
fn expect(tag: Option<&Tag>, kind: &str) -> Result<()> {
    match tag {
        Some(tag) if !says_nothing(tag) && !(tag.is_yaml_core_schema() && tag.suffix == kind) => unknown(tag),
        _ => Ok(()),
    }
}

fn unknown<T>(tag: &Tag) -> Result<T> {
    bail!("the tag '{}' can't be used here", tag.suffix)
}

/// A value that says what it is, like !!bool "false".
fn tagged(text: &str, tag: &Tag) -> Result<Json> {
    if !tag.is_yaml_core_schema() {
        return unknown(tag);
    }
    let value = match tag.suffix.as_str() {
        "str" => Some(text.into()),
        "null" => Some(Json::Null),
        "bool" => Some(plain_value(&text.to_lowercase())).filter(Json::is_boolean),
        "int" => whole(text).map(Json::Number),
        "float" => text.replace('_', "").parse().ok().and_then(Number::from_f64).map(Json::Number),
        _ => return unknown(tag),
    };
    value.with_context(|| format!("'{text}' isn't what its tag '{}' says", tag.suffix))
}

/// Roughly the memory a value takes, and how deeply it's nested.
fn measure(value: &Json) -> (usize, usize) {
    let within = |parts: &mut dyn Iterator<Item = (usize, &Json)>| {
        parts.fold((64, 1), |(size, depth), (name, part)| {
            let (more, deeper) = measure(part);
            (size + name + more, depth.max(deeper + 1))
        })
    };
    match value {
        Json::Array(list) => within(&mut list.iter().map(|part| (0, part))),
        Json::Object(map) => within(&mut map.iter().map(|(name, part)| (name.len(), part))),
        Json::String(text) => (64 + text.len(), 0),
        _ => (64, 0),
    }
}

fn plain_value(text: &str) -> Json {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Json::Null,
        "true" | "True" | "TRUE" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => true.into(),
        "false" | "False" | "FALSE" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => false.into(),
        _ => whole(text).or_else(|| fraction(text)).map(Json::Number).unwrap_or_else(|| text.into()),
    }
}

/// 12, 1_000, 0x1F, 0b101, 017 (which is 15) and 1:30 (which is 90).
fn whole(text: &str) -> Option<Number> {
    let (sign, digits) = signed(text);
    if !digits.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let clean = digits.replace('_', "");
    // Only digits, because Rust would also take a second sign.
    let read = |digits: &str, base: u32| {
        let only = digits.chars().all(|c| c.is_digit(base));
        if only { i128::from_str_radix(digits, base).ok() } else { None }
    };
    let value = if let Some(hex) = clean.strip_prefix("0x") {
        read(hex, 16)?
    } else if let Some(binary) = clean.strip_prefix("0b") {
        read(binary, 2)?
    } else if clean.len() > 1 && clean.starts_with('0') {
        read(&clean, 8)?
    } else if let Some((first, rest)) = clean.split_once(':') {
        rest.split(':').try_fold(read(first, 10)?, |sum, part| {
            let part = read(part, 10).filter(|n| part.len() <= 2 && *n < 60)?;
            sum.checked_mul(60)?.checked_add(part)
        })?
    } else {
        read(&clean, 10)?
    };
    let value = i128::from(sign) * value;
    i64::try_from(value).map(Number::from).or_else(|_| u64::try_from(value).map(Number::from)).ok()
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

    #[test]
    fn between_brackets_a_line_can_start_anywhere() {
        let models = "models:\n  - values: [\n      'web', # ours\n      'app'\n    ]\n    name: a\n  - name: b\n";
        let expected = json!({"models": [{"values": ["web", "app"], "name": "a"}, {"name": "b"}]});
        assert_eq!(parse(models).unwrap(), expected);
        assert_eq!(parse(&format!("\u{feff}{}", models.replace('\n', "\r\n"))).unwrap(), expected);
        let deep = "a:\n    b: [\n{'é': 1,\n'd': [\n'x'\n]\n  }\n]\n    c: \"]\n      [\"\n";
        assert_eq!(parse(deep).unwrap(), json!({"a": {"b": [{"é": 1, "d": ["x"]}], "c": "] ["}}));
        // It still knows where everything is in the file itself.
        let (text, places) = readable(deep).unwrap();
        assert_eq!(text.replace(' ', ""), deep.replace(' ', ""));
        let there = text.chars().zip(&places).filter(|(letter, _)| !letter.is_whitespace());
        assert!(there.into_iter().all(|(letter, at)| deep[*at..].starts_with(letter)));
        // What's wrong stays wrong, and says why.
        for (wrong, why) in [("a:\n  b: ['x'\n", "line 3"), ("a:\n  b: [\n'x'\n  c: 1\n", "line 4"), ("a: 1\n b: 2\n", "line 2")] {
            assert!(readable(wrong).is_none() && parse(wrong).unwrap_err().to_string().contains(why), "{wrong:?} {:?}", parse(wrong));
        }
        // A line can need more than one step, but someone's million spaces don't come back for every line.
        let far = " ".repeat(MAX_STEP * 2);
        let expected = json!({"a": {"b": ["x"], "c": 1}});
        assert_eq!(parse(&format!("a:\n{far}b: [\n'x'\n]\n{far}c: 1\n")).unwrap(), expected);
        let long = format!("a:\n  b: [\n{}]\n#{}\n{}# x\n", "'x',\n".repeat(50), "x", " ".repeat(1_000_000));
        assert!(loosened(&long, MAX_MOVED).unwrap().0.len() < long.len() + 60 * MAX_STEP);
        // It does give up at some point.
        let long = format!("a:\n  b: [\n{}]\n", "'x',\n".repeat(5));
        assert_eq!(loosened(&long, 5).unwrap_err().to_string(), "invalid indentation at line 8");
        assert!(loosened(&long, 6).is_ok());
    }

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
        let cases = cases.into_iter().chain([
            ("9223372036854775808", json!(9223372036854775808_u64)),
            ("-9223372036854775808", json!(i64::MIN)),
            ("0x-1", json!("0x-1")),
            ("-0x-8000000000000000", json!("-0x-8000000000000000")),
        ]);
        for (text, expected) in cases {
            assert_eq!(parse(&format!("a: {text}")).unwrap()["a"], expected, "{text:?}");
            if !text.is_empty() {
                assert_eq!(parse(&format!("['{text}']")).unwrap(), json!([text]));
            }
        }
        let text = "[!!str no, !!bool 'False', !!int '5', !!float 2, !!null x, ! 5, !!seq [1], !!map {b: 1}]";
        assert_eq!(parse(text).unwrap(), json!(["no", false, 5, 2.0, null, 5, [1], {"b": 1}]));
        assert_eq!(parse("on: |\n  no\n").unwrap(), json!({"on": "no\n"}));
    }

    #[test]
    fn settings_can_be_copied_from_elsewhere_in_the_file() {
        let text = "x: &x {a: 1, b: 1}\ny: &y {b: 2, c: 2}\none: {<<: *x, a: 9}\ntwo: {<<: [*x, *y], d: *x}\nlist: [*y]\n";
        let yaml = parse(text).unwrap();
        assert_eq!(yaml["one"], json!({"a": 9, "b": 1}));
        assert_eq!(yaml["two"], json!({"a": 1, "b": 1, "c": 2, "d": {"a": 1, "b": 1}}));
        assert_eq!(yaml["list"], json!([{"b": 2, "c": 2}]));
        assert_eq!(parse("{<<: {a: 1}, <<: {a: 2, b: 2}, b: 3}").unwrap(), json!({"a": 2, "b": 3}));
        assert_eq!(parse("&k foo: *k\na: &n bar\n*n : 1\n").unwrap(), json!({"foo": "foo", "a": "bar", "bar": 1}));
        assert_eq!(parse("{'<<': {a: 1}}").unwrap(), json!({"<<": {"a": 1}}));
    }

    #[test]
    fn broken_files_are_errors() {
        for text in [
            "a: [",
            "a: *nowhere",
            "---\na: 1\n---\nb: 2\n",
            "? [1, 2]\n: x\n",
            "a: b: c",
            "{<<: no}",
            "{<<: [1]}",
            "!!bool maybe",
            "!mine 5",
            "!!map [1]",
        ] {
            assert!(parse(text).is_err(), "{text:?}");
        }
        assert_eq!(parse("").unwrap(), json!(null));
        assert_eq!(parse("# nothing\n").unwrap(), json!(null));
        let mut laughs = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for i in 1..12 {
            laughs += &format!("a{i}: &a{i} [{}]\n", vec![format!("*a{}", i - 1); 10].join(", "));
        }
        assert!(parse(&laughs).unwrap_err().to_string().contains("repeats itself"));
        // Each of these is shallow, but together they'd be 15,000 levels deep.
        let wrap = |inner: &str| format!("{}{inner}{}", "[".repeat(150), "]".repeat(150));
        let mut chain = format!("a0: &a0 {}\n", wrap("x"));
        for i in 1..100 {
            chain += &format!("a{i}: &a{i} {}\n", wrap(&format!("*a{}", i - 1)));
        }
        assert!(parse(&chain).unwrap_err().to_string().contains("nested too deeply"));
        let long = "x".repeat(1_000_000);
        let layers: String = (0..90).map(|i| format!("&l{i} [")).collect();
        for text in [
            format!("a: &a {long}\nb: [{}]\n", vec!["*a"; 1000].join(", ")),
            format!("a: &a {long}\nb: [{}]\n", vec!["{*a : 1}"; 1000].join(", ")),
            format!("a: &a {long}\nb: {layers}{}{}\n", vec!["*a"; 20].join(", "), "]".repeat(90)),
        ] {
            assert!(parse(&text).unwrap_err().to_string().contains("repeats itself"));
        }
        assert!(parse("a: {&m <<: {b: 1}}").is_err());
        assert!(parse(&format!("{}{}", "[".repeat(100_000), "]".repeat(100_000))).is_err());
    }
}
