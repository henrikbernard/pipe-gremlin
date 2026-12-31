//! Where a line goes in a .yml file. The parser says where everything is, and whatever is in the file already stays the way someone wrote
//! it. When it isn't clear where something belongs, this doesn't put it anywhere.

use std::ops::Range;

use saphyr_parser::{Event, Parser, ScalarStyle};
use serde_json::Value as Json;

use super::{newline, sql::Slot};
use crate::{attack::yaml_text, project, yaml};

/// A part of a file, and where it is, in bytes.
#[derive(Debug)]
struct Spot {
    at: Range<usize>,
    what: What,
    /// Whether another part of the file can repeat it.
    is_shared: bool,
}

#[derive(Debug)]
enum What {
    Text(String, ScalarStyle),
    List(Vec<Spot>),
    Map(Vec<(String, Spot)>),
    /// What's in another part of the file.
    Repeated,
}

/// One more thing for a list or a mapping. Which of the two it is depends on how the file writes the rest.
struct Addition {
    /// The lines that it takes, for when everything has a line of its own.
    lines: Vec<String>,
    /// The same between brackets.
    inline: String,
}

impl Spot {
    fn read(text: &str) -> Option<Self> {
        // This also says no to what's nested too deeply.
        yaml::parse(text).ok()?;
        // The parser counts letters.
        let (text, places) = yaml::readable(text)?;
        let mut events = Parser::new_from_str(&text).filter_map(Result::ok).map(|(event, span)| {
            let place = |at: usize| places[at.min(places.len() - 1)];
            (event, place(span.start.index())..place(span.end.index()))
        });
        loop {
            match events.next()? {
                (Event::StreamStart | Event::DocumentStart(_), _) => {}
                first => return Self::part(first, &mut events),
            }
        }
    }

    fn part<'a>(first: (Event<'a>, Range<usize>), rest: &mut impl Iterator<Item = (Event<'a>, Range<usize>)>) -> Option<Self> {
        let (event, at) = first;
        let (anchor, what, end) = match event {
            Event::Alias(_) => (0, What::Repeated, at.end),
            Event::Scalar(text, style, anchor, _) => (anchor, What::Text(text.into_owned(), style), at.end),
            Event::SequenceStart(anchor, _) => {
                let mut items = Vec::new();
                loop {
                    match rest.next()? {
                        (Event::SequenceEnd, end) => break (anchor, What::List(items), end.end),
                        next => items.push(Self::part(next, rest)?),
                    }
                }
            }
            Event::MappingStart(anchor, _) => {
                let mut items = Vec::new();
                loop {
                    match rest.next()? {
                        (Event::MappingEnd, end) => break (anchor, What::Map(items), end.end),
                        next => {
                            let key = Self::part(next, rest)?;
                            let mut value = Self::part(rest.next()?, rest)?;
                            if value.is_nothing() {
                                // The parser only knows that it isn't there when it finds the next one.
                                value.at = key.at.end..key.at.end;
                            }
                            let What::Text(name, _) = key.what else { return None };
                            items.push((name, value));
                        }
                    }
                }
            }
            _ => return None,
        };
        Some(Self { at: at.start..end, what, is_shared: anchor > 0 })
    }

    fn is_nothing(&self) -> bool {
        matches!(&self.what, What::Text(text, ScalarStyle::Plain) if text.is_empty())
    }

    fn text(&self) -> Option<&str> {
        if let What::Text(text, _) = &self.what { Some(text) } else { None }
    }

    fn items(&self) -> Option<&[Self]> {
        if let What::List(items) = &self.what { Some(items) } else { None }
    }

    /// Whether it's between brackets.
    fn is_inline(&self, file: &str) -> bool {
        file[self.at.start..].starts_with(['[', '{'])
    }

    /// Where the last thing in it ends.
    fn end(&self, file: &str) -> usize {
        let last = match &self.what {
            What::List(items) => items.last(),
            What::Map(items) => items.last().map(|(_, value)| value),
            _ => None,
        };
        match last.filter(|_| !self.is_inline(file)) {
            Some(last) => last.end(file),
            // A text of several lines goes on until the next thing.
            None => self.at.start + file[self.at.clone()].trim_end().len(),
        }
    }

    /// What a mapping says about this. If someone wrote it twice, nobody knows which one they mean.
    fn get(&self, name: &str) -> Option<&Self> {
        let What::Map(items) = &self.what else { return None };
        let mut found = items.iter().filter(|(key, _)| key == name).map(|(_, value)| value);
        found.next().filter(|_| found.next().is_none())
    }

    /// The only one in a list with this name.
    fn named(&self, is_it: impl Fn(&str) -> bool) -> Option<&Self> {
        let mut found = self.items()?.iter().filter(|item| item.get("name").and_then(Self::text).is_some_and(&is_it));
        found.next().filter(|_| found.next().is_none())
    }

    /// Whether anything in here is called this.
    fn has(&self, name: &str) -> bool {
        match &self.what {
            What::List(items) => items.iter().any(|item| item.has(name)),
            What::Map(items) => items.iter().any(|(key, value)| key == name || value.has(name)),
            _ => false,
        }
    }

    /// Puts something behind the last item of a list.
    fn add(&self, file: &str, new: &[Addition]) -> Option<Slot> {
        let items = self.items().filter(|_| !self.is_shared)?;
        if self.is_inline(file) {
            let texts: Vec<&str> = new.iter().map(|new| new.inline.as_str()).collect();
            let Some(last) = items.last() else { return Some(Slot { at: self.at.start + 1, text: texts.join(", ") }) };
            // Each on a line of its own, if that's how the others are.
            let lead = before(file, last.at.start);
            let gap = if lead.trim().is_empty() { format!("{}{lead}", newline(file)) } else { " ".into() };
            return Some(Slot { at: last.end(file), text: texts.iter().map(|text| format!(",{gap}{text}")).collect() });
        }
        let last = items.last()?;
        // The same spaces and the same dash in front of it.
        let lead = before(file, last.at.start);
        let is_dash = lead.trim() == "-";
        let blank = " ".repeat(lead.chars().count());
        let lines = new.iter().flat_map(|new| {
            let first = new.lines.first().map(|line| format!("{lead}{line}"));
            first.into_iter().chain(new.lines.iter().skip(1).map(|line| format!("{blank}{line}")))
        });
        if is_dash { below(file, last.end(file), lines) } else { None }
    }

    /// Puts something behind the last setting of a mapping.
    fn set(&self, file: &str, name: &str, value: &Addition) -> Option<Slot> {
        let What::Map(items) = &self.what else { return None };
        let (_, last) = items.last().filter(|_| !self.is_shared)?;
        if self.is_inline(file) {
            return Some(Slot { at: last.end(file), text: format!(", {name}: {}", value.inline) });
        }
        let lead = before(file, self.at.start);
        let is_dash = lead.trim().chars().all(|c| c == '-');
        let blank = " ".repeat(lead.chars().count());
        let lines = [format!("{blank}{name}:")].into_iter().chain(value.lines.iter().map(|line| format!("{blank}  {line}")));
        if is_dash { below(file, last.end(file), lines) } else { None }
    }
}

/// What's in front of this on the same line.
fn before(file: &str, at: usize) -> &str {
    &file[file[..at].rfind('\n').map_or(0, |line| line + 1)..at]
}

/// Puts lines below the one that ends here. There can only be a comment behind it.
fn below(file: &str, end: usize, lines: impl Iterator<Item = String>) -> Option<Slot> {
    let rest = file[end..].split('\n').next().unwrap_or_default();
    let rest = rest.strip_suffix('\r').unwrap_or(rest);
    let is_free = rest.trim().is_empty() || (rest.starts_with([' ', '\t']) && rest.trim_start().starts_with('#'));
    is_free.then(|| Slot { at: end + rest.len(), text: lines.map(|line| format!("{}{line}", newline(file))).collect() })
}

impl Addition {
    fn line(text: &str) -> Self {
        // A mapping can't be without its own brackets between those of a list.
        let is_map = text.contains(": ") && !text.starts_with(['"', '\'', '{']);
        Self { lines: vec![text.into()], inline: if is_map { format!("{{{text}}}") } else { text.into() } }
    }

    /// A list with one thing in it.
    fn list(item: &Self) -> Self {
        let lines = item.lines.iter().enumerate().map(|(i, line)| format!("{}{line}", if i == 0 { "- " } else { "  " }));
        Self { lines: lines.collect(), inline: format!("[{}]", item.inline) }
    }
}

/// Where a file says something about a seed, a model or a table of a source.
fn about<'a>(file: &'a Spot, id: &str) -> Option<&'a Spot> {
    let (kind, name) = id.split_once('.')?;
    if kind == "source" {
        let (group, table) = name.split_once('.')?;
        return file.get("sources")?.named(|name| name == group)?.get("tables")?.named(|name| name == table);
    }
    let mut found = ["models", "seeds"].iter().filter_map(|key| file.get(key)?.named(|other| other == name));
    found.next().filter(|_| found.next().is_none())
}

/// What it says about a column. That's nothing when there's more than one of them with this name, because then nobody knows which one.
enum Said<'a> {
    Once(&'a Spot),
    Never,
    Often,
}

fn column<'a>(node: &'a Spot, name: &str) -> Said<'a> {
    let all = node.get("columns").and_then(Spot::items).unwrap_or_default();
    let is_it = |item: &&Spot| item.get("name").and_then(Spot::text).is_some_and(|other| other.eq_ignore_ascii_case(name));
    match all.iter().filter(is_it).collect::<Vec<_>>()[..] {
        [] => Said::Never,
        [one] => Said::Once(one),
        _ => Said::Often,
    }
}

/// Adds values to the list of the only accepted_values on this column that has exactly these.
pub fn add_values(file: &str, id: &str, name: &str, known: &[String], values: &[String]) -> Option<Slot> {
    let all = Spot::read(file)?;
    let Said::Once(column) = column(about(&all, id)?, name) else { return None };
    let checks = ["tests", "data_tests"].iter().filter_map(|key| column.get(key)?.items()).flatten();
    let lists = checks.filter_map(|check| {
        // The name can also be one of the settings.
        let is_named = || check.get("test_name").and_then(Spot::text) == Some("accepted_values");
        let own = check.get("accepted_values").or_else(|| is_named().then_some(check))?;
        let list = own.get("arguments").unwrap_or(own).get("values")?;
        // A bare no isn't the text "no".
        let read = |item: &Spot| yaml::parse(&file[item.at.clone()]).ok().and_then(|value| project::text(&value));
        let is_it = list.items()?.iter().map(read).eq(known.iter().map(|value| Some(value.clone())));
        is_it.then_some(list)
    });
    let lists: Vec<&Spot> = lists.collect();
    let [list] = lists[..] else { return None };
    let last = list.items()?.last().map(|last| &last.what);
    let write = |value: &String| match last {
        Some(What::Text(_, ScalarStyle::SingleQuoted)) => format!("'{}'", value.replace('\'', "''")),
        Some(What::Text(_, ScalarStyle::DoubleQuoted)) => serde_json::Value::from(value.as_str()).to_string(),
        // A number in a list of numbers.
        Some(What::Text(text, ScalarStyle::Plain)) if is_number(text) && is_number(value) => value.clone(),
        _ => yaml_text(value),
    };
    let slot = list.add(file, &values.iter().map(|value| Addition::line(&write(value))).collect::<Vec<_>>())?;
    let text = |value: &Json| value.as_str().map_or_else(|| value.to_string(), String::from);
    grows_by(file, slot, |new| new.iter().map(|value| text(value)).eq(values.iter().cloned()))
}

/// Whether a bare text is a number, and stays the same when dbt reads it as one.
fn is_number(text: &str) -> bool {
    yaml::parse(text).is_ok_and(|value| value.as_number().is_some_and(|number| number.to_string() == text))
}

/// Adds a check to a column of something that this file is about.
pub fn add_check(file: &str, id: &str, name: &str, is_quoted: bool, check: &str) -> Option<Slot> {
    let all = Spot::read(file)?;
    let node = about(&all, id)?;
    // Before dbt 1.8, it doesn't know the new word. And it refuses a column that has both.
    let word = if all.has("tests") && !all.has("data_tests") { "tests" } else { "data_tests" };
    // Older versions don't know this either.
    let is_old =
        |check: &Spot| ["accepted_values", "relationships"].iter().any(|key| check.get(key).is_some_and(|c| c.get("arguments").is_none()));
    let check = match check.strip_prefix("accepted_values: {arguments: ").and_then(|rest| rest.strip_suffix('}')) {
        Some(plain) if any(&all, &is_old) => format!("accepted_values: {plain}"),
        _ => check.to_string(),
    };
    let checks = Addition::list(&Addition::line(&check));
    // Somewhere else in the file, it can also be about all of the columns or tables. Then this isn't one more thing any more.
    let is_one = |new: &[&Json]| new.len() == 1;
    match column(node, name) {
        Said::Once(column) => {
            let own = ["tests", "data_tests"].iter().find_map(|key| column.get(key));
            let slot = match own {
                Some(own) => own.add(file, &[Addition::line(&check)]),
                None => column.set(file, word, &checks),
            };
            return grows_by(file, slot?, is_one);
        }
        Said::Often => return None,
        Said::Never => {}
    }
    let mut item = Addition { lines: vec![format!("name: {}", yaml_text(name))], inline: format!("name: {}", yaml_text(name)) };
    if is_quoted {
        item.lines.push("quote: true".into());
        item.inline += ", quote: true";
    }
    item.lines.push(format!("{word}:"));
    item.lines.extend(checks.lines.iter().map(|line| format!("  {line}")));
    item.inline = format!("{{{}, {word}: {}}}", item.inline, checks.inline);
    let slot = match node.get("columns") {
        Some(columns) => columns.add(file, &[item]),
        None => node.set(file, "columns", &Addition::list(&item)),
    };
    grows_by(file, slot?, is_one)
}

/// The same place, if all that this does to what the file says is adding something, and that's what it should be.
fn grows_by(file: &str, slot: Slot, is_it: impl Fn(&[&Json]) -> bool) -> Option<Slot> {
    let new = format!("{}{}{}", &file[..slot.at], slot.text, &file[slot.at..]);
    let (old, new, mut found) = (yaml::parse(file).ok()?, yaml::parse(&new).ok()?, Vec::new());
    (added(&old, &new, &mut found) && is_it(&found)).then_some(slot)
}

/// Whether the new one has everything that the old one has, in the same place. Finds what else it has.
fn added<'a>(old: &Json, new: &'a Json, found: &mut Vec<&'a Json>) -> bool {
    match (old, new) {
        (Json::Array(old), Json::Array(new)) => {
            let is_same = old.len() <= new.len() && old.iter().zip(new).all(|(old, new)| added(old, new, found));
            found.extend(new.iter().skip(old.len()));
            is_same
        }
        (Json::Object(old), Json::Object(new)) => {
            let is_same = old.iter().all(|(key, old)| new.get(key).is_some_and(|new| added(old, new, found)));
            found.extend(new.iter().filter(|(key, _)| !old.contains_key(*key)).map(|(_, value)| value));
            is_same
        }
        _ => old == new,
    }
}

/// Whether this goes for any part of a file.
fn any(spot: &Spot, is_it: &dyn Fn(&Spot) -> bool) -> bool {
    let within = match &spot.what {
        What::List(items) => items.iter().any(|item| any(item, is_it)),
        What::Map(items) => items.iter().any(|(_, value)| any(value, is_it)),
        _ => false,
    };
    within || is_it(spot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(file: &str, slot: Option<Slot>) -> Option<String> {
        slot.map(|Slot { at, text }| format!("{}{text}{}", &file[..at], &file[at..]))
    }

    fn texts(all: &[&str]) -> Vec<String> {
        all.iter().map(|text| text.to_string()).collect()
    }

    #[test]
    fn a_new_value_goes_at_the_end_of_the_list() {
        let file = |values: &str| {
            format!(
                "version: 2\n\nmodels:\n  - name: bikes\n    columns:\n      - name: brånd\n        description: |\n          a: b\n\n      \
                 - name: model\n        data_tests:\n          - unique\n          - accepted_values:\n              arguments:\n                \
                 values: {values}\n              config: {{severity: warn}}\n  - name: trips\n"
            )
        };
        for (values, known, new, expected) in [
            ("[classic, electric]", &["classic", "electric"][..], &["cargo"][..], "[classic, electric, cargo]"),
            ("['a', 'b'] # all", &["a", "b"], &["it's"], "['a', 'b', 'it''s'] # all"),
            ("[\"a\"]", &["a"], &["b c", "d"], "[\"a\", \"b c\", \"d\"]"),
            ("[1, 2]", &["1", "2"], &["3"], "[1, 2, 3]"),
            ("[1, 2]", &["1", "2"], &["03"], "[1, 2, \"03\"]"),
            ("[a, no]", &["a", "no"], &["b"], ""),
            ("[]", &[], &["a", "yes"], "[a, \"yes\"]"),
            (
                "[\n                  a,\n                  b,\n                ]",
                &["a", "b"],
                &["c", "d"],
                "[\n                  a,\n                  b,\n                  c,\n                  d,\n                ]",
            ),
            (
                "\n                  - classic\n                  # The new ones\n                  - 'electric' # with a motor",
                &["classic", "electric"],
                &["cargo", "tandem"],
                "\n                  - classic\n                  # The new ones\n                  - 'electric' # with a motor\n                  \
                 - 'cargo'\n                  - 'tandem'",
            ),
            // Where the bracket is doesn't matter.
            (
                "[\n                  'a',\n                  'b'\n                ]",
                &["a", "b"],
                &["c"],
                "[\n                  'a',\n                  'b',\n                  'c'\n                ]",
            ),
            // Not indented at all, which YAML allows.
            ("\n                - a", &["a"], &["b"], "\n                - a\n                - b"),
            // Something else in the file can use the same list, or it isn't the one that it should be.
            ("&all [a]", &["a"], &["b"], ""),
            ("[a, b]", &["a"], &["b"], ""),
        ] {
            let (known, new) = (texts(known), texts(new));
            let slot = add_values(&file(values), "model.bikes", "Model", &known, &new);
            let expected = Some(expected).filter(|text| !text.is_empty()).map(file);
            assert_eq!(put(&file(values), slot), expected, "{values}");
            let windows = file(values).replace('\n', "\r\n");
            let slot = add_values(&windows, "model.bikes", "model", &known, &new);
            assert_eq!(put(&windows, slot), expected.map(|text| text.replace('\n', "\r\n")), "{values}");
        }
    }

    #[test]
    fn a_value_only_goes_in_when_it_is_clear_which_list_that_is() {
        let one = "{accepted_values: {values: [a]}}";
        for (checks, is_clear) in [
            (format!("tests: [{one}]"), true),
            ("tests: [{test_name: accepted_values, values: [a]}]".into(), true),
            (format!("tests: [{one}, {one}]"), false),
            (format!("tests: [{one}]\n    data_tests: [{one}]"), false),
            ("tests: [{accepted_values: {values: *list}}]".into(), false),
            ("tests: [{other: {values: [a]}}]".into(), false),
        ] {
            let file = format!("x: &list [a]\nseeds:\n- name: s\n  columns:\n  - name: c\n    {checks}\n");
            assert_eq!(add_values(&file, "seed.s", "c", &texts(&["a"]), &texts(&["b"])).is_some(), is_clear, "{checks}");
        }
        assert_eq!(add_values("models: [", "model.m", "c", &[], &texts(&["b"])), None);
    }

    #[test]
    fn a_check_goes_where_the_file_already_is_about_that_column() {
        let start = "sources:\n  - name: shop\n    tables:\n      - name: orders\n";
        for (rest, expected) in [
            // Nothing about any column yet.
            ("", "        columns:\n          - name: id\n            data_tests:\n              - unique\n"),
            (
                "        columns:\n          - name: day\n            tests: [not_null]\n      - name: other\n",
                "        columns:\n          - name: day\n            tests: [not_null]\n          - name: id\n            tests:\n              \
                 - unique\n      - name: other\n",
            ),
            (
                "        columns:\n          - name: id\n            description: >\n              The\n              number\n\n      - name: other\n",
                "        columns:\n          - name: id\n            description: >\n              The\n              number\n            \
                 data_tests:\n              - unique\n\n      - name: other\n",
            ),
            ("        columns:\n        - {name: id}\n", "        columns:\n        - {name: id, data_tests: [unique]}\n"),
            ("        columns: [{name: day}]\n", "        columns: [{name: day}, {name: id, data_tests: [unique]}]\n"),
            (
                "        columns:\n          - name: id\n            tests:\n              - not_null:\n                  config: {severity: warn}  # for now\n",
                "        columns:\n          - name: id\n            tests:\n              - not_null:\n                  config: {severity: warn}  # for \
                 now\n              - unique\n",
            ),
            ("        columns:\n          - name: id\n            data_tests: [not_null]", {
                "        columns:\n          - name: id\n            data_tests: [not_null, unique]"
            }),
        ] {
            let file = format!("{start}{rest}");
            let slot = add_check(&file, "source.shop.orders", "id", false, "unique");
            assert_eq!(put(&file, slot), Some(format!("{start}{expected}")), "{rest}");
        }
        for rest in ["        columns:\n", "        columns:\n          - name: id\n          - name: ID\n", "        columns: *all\n"] {
            let file = format!("a: &all []\n{start}{rest}");
            assert_eq!(add_check(&file, "source.shop.orders", "id", false, "unique"), None, "{rest}");
        }
        assert_eq!(add_check(start, "source.shop.other", "id", false, "unique"), None);
    }

    #[test]
    fn a_check_is_written_the_way_that_this_dbt_knows() {
        let check = "accepted_values: {arguments: {values: [a, \"b c\"]}}";
        let file = |more: &str| format!("seeds:\n  - name: s\n    columns: [{{name: c, data_tests: [{more}]}}]\n");
        for (more, expected) in [
            ("unique", format!("unique, {{{check}}}")),
            ("{relationships: {to: x}}", "{relationships: {to: x}}, {accepted_values: {values: [a, \"b c\"]}}".into()),
        ] {
            let slot = add_check(&file(more), "seed.s", "c", false, check);
            assert_eq!(put(&file(more), slot), Some(file(&expected)));
        }
        let slot = add_check("seeds:\n  - name: s\n", "seed.s", "order", true, "unique").unwrap();
        assert_eq!(slot.text, "\n    columns:\n      - name: order\n        quote: true\n        data_tests:\n          - unique");
        // Settings from another part of the file would be gone.
        let merged = "x: &x {data_tests: [not_null]}\nseeds:\n  - name: s\n    columns:\n      - name: c\n        <<: *x\n";
        assert_eq!(add_check(merged, "seed.s", "c", false, "unique"), None);
    }
}
