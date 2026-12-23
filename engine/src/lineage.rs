//! Which table is made from which, inside a step.
//!
//! Postgres knows which tables a step read and which ones it wrote, but not what went where. The SQL in the
//! code says that. It's only ever used to narrow down what Postgres saw, never to add something to it.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::postgres::{Catalog, Name};

/// The way some SQL calls a table.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mention {
    pub schema: Option<String>,
    pub name: String,
}

/// A statement that puts rows in a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    pub into: Mention,
    pub from: Vec<Mention>,
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// Small letters, unless it was in quotes.
    Word(String),
    Sign(char),
    /// What's between dollar signs is usually the code of a function.
    Inner(String),
}

impl Token {
    fn is(&self, word: &str) -> bool {
        matches!(self, Self::Word(text) if text == word)
    }

    fn any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }
}

/// Words that can come right after the name of a table in a FROM, and aren't another name for it.
const AFTER_TABLE: [&str; 24] = [
    "where",
    "join",
    "left",
    "right",
    "inner",
    "outer",
    "full",
    "cross",
    "natural",
    "on",
    "using",
    "group",
    "order",
    "having",
    "limit",
    "offset",
    "union",
    "except",
    "intersect",
    "window",
    "for",
    "set",
    "when",
    "returning",
];

/// What some SQL says.
#[derive(Clone, Debug, Default)]
pub struct Said {
    /// Every statement that puts rows somewhere, in order.
    pub flows: Vec<Flow>,
    /// What's read by statements that only read. A program can put that anywhere.
    pub looks: Vec<Mention>,
}

impl Said {
    pub fn add(&mut self, sql: &str) {
        for statement in split(sql) {
            for token in &statement {
                if let Token::Inner(code) = token {
                    self.add(code);
                }
            }
            let targets = targets(&statement);
            if !targets.is_empty() {
                self.flows.extend(targets);
            } else if statement[0].any(&["select", "with"]) || statement[0] == Token::Sign('(') {
                self.looks.extend(sources(&statement, &HashSet::new()));
            }
        }
    }
}

/// The tables that a statement puts rows in, and where it gets them.
fn targets(tokens: &[Token]) -> Vec<Flow> {
    let at = |i: usize| tokens.get(i);
    let is = |i: usize, word: &str| at(i).is_some_and(|token| token.is(word));
    let skip = |mut i: usize, words: &[&str]| {
        while at(i).is_some_and(|token| token.any(words)) {
            i += 1;
        }
        i
    };
    // Moves an existing table to another name, which many scripts do to put a new version in place.
    if is(0, "alter") {
        let start = skip(1, &["table", "materialized", "view", "if", "exists", "only"]);
        let Some((old, next)) = name(tokens, start) else { return Vec::new() };
        let new = match at(next + 2) {
            Some(Token::Word(new)) if is(next, "rename") && is(next + 1, "to") => Mention { name: new.clone(), ..old.clone() },
            Some(Token::Word(schema)) if is(next, "set") && is(next + 1, "schema") => {
                Mention { schema: Some(schema.clone()), ..old.clone() }
            }
            _ => return Vec::new(),
        };
        return vec![Flow { into: new, from: vec![old] }];
    }
    if at(0).is_some_and(|first| first.any(&["drop", "grant", "revoke", "comment", "analyze", "vacuum", "lock", "reindex", "cluster"])) {
        return Vec::new();
    }

    // It can empty several at once.
    if is(0, "truncate") {
        let mut start = skip(1, &["table", "only"]);
        let mut emptied = Vec::new();
        while let Some((into, next)) = name(tokens, start) {
            emptied.push(Flow { into, from: Vec::new() });
            if at(next) != Some(&Token::Sign(',')) {
                break;
            }
            start = skip(next + 1, &["only"]);
        }
        return emptied;
    }

    let mut targets: Vec<Mention> = Vec::new();
    // Written in the WITH in front of the real statement.
    let mut inner: Vec<Mention> = Vec::new();
    let mut places = HashSet::new();
    let mut target = |start: usize| {
        if let Some((mention, _)) = name(tokens, start) {
            places.insert(start);
            let count = |sign: char| tokens[..start].iter().filter(|token| **token == Token::Sign(sign)).count();
            if is(0, "with") && count('(') > count(')') {
                inner.push(mention.clone());
            }
            targets.push(mention);
        }
    };
    let creates = is(0, "create");
    for i in 0..tokens.len() {
        let before = |word: &str| i > 0 && is(i - 1, word);
        let Token::Word(word) = &tokens[i] else { continue };
        match word.as_str() {
            "into" => target(skip(i + 1, &["only", "temp", "temporary", "unlogged", "table"])),
            // Not "for update", "do update set" or "on update cascade".
            "update" if !before("for") && !before("do") && !before("on") && !is(i + 1, "set") => target(skip(i + 1, &["only"])),
            "delete" if is(i + 1, "from") => target(skip(i + 2, &["only"])),
            "table" | "view" if creates && i <= 6 && targets_none(&tokens[..i]) => target(skip(i + 1, &["if", "not", "exists"])),
            "refresh" if i == 0 => target(skip(1, &["materialized", "view", "concurrently"])),
            "copy" if i == 0 => {
                // From a file or a program into the table. The other way around, it's read.
                let after = name(tokens, 1).map(|(_, next)| if at(next) == Some(&Token::Sign('(')) { close(tokens, next) } else { next });
                if after.is_some_and(|next| is(next, "from")) {
                    target(1);
                }
            }
            _ => {}
        }
    }
    if targets.is_empty() {
        return Vec::new();
    }
    let from = sources(tokens, &places);
    if !tokens.iter().any(|token| token.is("returning")) {
        inner.clear();
    }
    let flow = |into: Mention| {
        // The rows that it deletes there can go on to another table.
        let passed = inner.iter().filter(|mention| !inner.contains(&into) && !from.contains(mention));
        Flow { from: from.iter().chain(passed).filter(|mention| **mention != into).cloned().collect(), into }
    };
    targets.into_iter().map(flow).collect()
}

/// The tables that a statement reads. At these places are the ones that it writes.
fn sources(tokens: &[Token], places: &HashSet<usize>) -> Vec<Mention> {
    let at = |i: usize| tokens.get(i);
    let is = |i: usize, word: &str| at(i).is_some_and(|token| token.is(word));
    let skip = |mut i: usize, words: &[&str]| {
        while at(i).is_some_and(|token| token.any(words)) {
            i += 1;
        }
        i
    };
    // Names that only mean something in this statement.
    let mut inside: HashSet<&str> = HashSet::new();
    for i in 0..tokens.len() {
        if let Token::Word(word) = &tokens[i] {
            let columns = at(i + 1) == Some(&Token::Sign('('));
            let next = if columns { close(tokens, i + 1) } else { i + 1 };
            let body = skip(next + 1, &["not", "materialized"]);
            if is(next, "as")
                && at(body) == Some(&Token::Sign('('))
                && i > 0
                && (tokens[i - 1].any(&["with", "recursive"]) || tokens[i - 1] == Token::Sign(','))
            {
                inside.insert(word);
            }
        }
    }
    let mut from: Vec<Mention> = Vec::new();
    let mut add = |mention: Mention| {
        let known = mention.schema.is_none() && inside.contains(mention.name.as_str());
        if !known && !from.contains(&mention) {
            from.push(mention);
        }
    };
    // What the tables are called in this statement. With that in front, it's a column.
    let mut called: HashSet<String> = HashSet::new();
    for i in 0..tokens.len() {
        let list = tokens[i].any(&["from", "join", "using"]) && !(i > 0 && is(i - 1, "delete"));
        if list {
            // One table, or several with commas in between.
            let mut start = i + 1;
            loop {
                start = skip(start, &["only", "lateral"]);
                let Some((mention, next)) = name(tokens, start) else { break };
                if at(next) == Some(&Token::Sign('(')) {
                    break;
                }
                called.insert(mention.name.clone());
                add(mention);
                let mut next = skip(next, &["as"]);
                if let Some(Token::Word(word)) = at(next).filter(|token| !token.any(&AFTER_TABLE)) {
                    called.insert(word.clone());
                    next += 1;
                }
                if at(next) != Some(&Token::Sign(',')) {
                    break;
                }
                start = next + 1;
            }
        }
    }
    let mut i = 0;
    while i < tokens.len() {
        // With a schema in front, it can only be a table. Or a column of a subquery, but that's never one that exists.
        if let Some((mention, next)) = name(tokens, i) {
            let table = mention.schema.as_ref().is_some_and(|schema| !called.contains(schema));
            if table && !places.contains(&i) && at(next) != Some(&Token::Sign('(')) {
                add(mention);
            }
            i = next.max(i + 1);
        } else {
            i += 1;
        }
    }
    from
}

/// Whether this can still be the start of CREATE … TABLE.
fn targets_none(before: &[Token]) -> bool {
    let words = ["create", "or", "replace", "global", "local", "temp", "temporary", "unlogged", "recursive", "materialized", "foreign"];
    before.iter().all(|token| token.any(&words))
}

/// The place after the bracket that belongs to this one.
fn close(tokens: &[Token], start: usize) -> usize {
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate().skip(start) {
        match token {
            Token::Sign('(') => depth += 1,
            Token::Sign(')') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return i + 1;
        }
    }
    tokens.len()
}

/// A name with dots in it, and the place after it. Only the last two parts matter.
fn name(tokens: &[Token], start: usize) -> Option<(Mention, usize)> {
    let word = |i: usize| match tokens.get(i) {
        Some(Token::Word(word)) => Some(word.clone()),
        _ => None,
    };
    let mut parts = vec![word(start)?];
    let mut next = start + 1;
    while tokens.get(next) == Some(&Token::Sign('.')) {
        let Some(part) = word(next + 1) else { break };
        parts.push(part);
        next += 2;
    }
    let name = parts.pop()?;
    Some((Mention { schema: parts.pop(), name }, next))
}

/// Cuts SQL into statements and those into words. What's in quotes or in a comment says nothing.
fn split(sql: &str) -> Vec<Vec<Token>> {
    let chars: Vec<char> = sql.chars().collect();
    let (mut all, mut now) = (Vec::new(), Vec::new());
    let mut i = 0;
    // A line that starts with a backslash is a command for psql, and ends with that line.
    let mut command = false;
    let mut fresh = true;
    while i < chars.len() {
        let (c, next) = (chars[i], chars.get(i + 1).copied());
        let at_start = fresh;
        fresh = c == '\n' || (fresh && c.is_whitespace());
        match c {
            '\n' if command => {
                command = false;
                all.push(std::mem::take(&mut now));
                i += 1;
            }
            '\\' if at_start => {
                command = true;
                all.push(std::mem::take(&mut now));
                i += 1;
            }
            '-' if next == Some('-') => i = find(&chars, i, "\n").unwrap_or(chars.len()),
            '/' if next == Some('*') => {
                let mut depth = 0;
                while i < chars.len() {
                    match (chars[i], chars.get(i + 1)) {
                        ('/', Some('*')) => (depth, i) = (depth + 1, i + 2),
                        ('*', Some('/')) => (depth, i) = (depth - 1, i + 2),
                        _ => i += 1,
                    }
                    if depth == 0 {
                        break;
                    }
                }
            }
            '\'' => {
                let escapes = i > 0 && matches!(chars[i - 1], 'e' | 'E');
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    i += if escapes && chars[i] == '\\' { 2 } else { 1 };
                }
                i += 1;
                // Something was here, so what follows doesn't belong to what came before.
                now.push(Token::Sign('\''));
            }
            '"' => {
                let mut text = String::new();
                i += 1;
                while i < chars.len() {
                    if chars[i] == '"' {
                        if chars.get(i + 1) != Some(&'"') {
                            break;
                        }
                        i += 1;
                    }
                    text.push(chars[i]);
                    i += 1;
                }
                i += 1;
                now.push(Token::Word(text));
            }
            '$' if dollar(&chars, i).is_some() => {
                let tag = dollar(&chars, i).unwrap_or_default();
                let start = i + tag.chars().count();
                let end = find(&chars, start, &tag).unwrap_or(chars.len());
                now.push(Token::Inner(chars[start..end].iter().collect()));
                i = end + tag.chars().count();
            }
            ';' => {
                all.push(std::mem::take(&mut now));
                i += 1;
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '$')) {
                    i += 1;
                }
                now.push(Token::Word(chars[start..i].iter().collect::<String>().to_lowercase()));
            }
            c => {
                if !c.is_whitespace() {
                    now.push(Token::Sign(c));
                }
                i += 1;
            }
        }
    }
    all.push(now);
    all.retain(|statement| !statement.is_empty());
    all
}

fn find(chars: &[char], start: usize, text: &str) -> Option<usize> {
    let text: Vec<char> = text.chars().collect();
    (start..chars.len()).find(|i| chars[*i..].starts_with(&text))
}

/// $$ or $name$
fn dollar(chars: &[char], start: usize) -> Option<String> {
    let end = (start + 1..chars.len()).find(|i| !(chars[*i].is_alphanumeric() || chars[*i] == '_'))?;
    let digit = chars.get(start + 1).is_some_and(char::is_ascii_digit);
    (chars[end] == '$' && !digit).then(|| chars[start..=end].iter().collect())
}

/// The texts in a program, which is where its SQL is. Pieces that are joined together count as one.
pub fn strings(code: &str, comment: &str) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let mut all: Vec<String> = Vec::new();
    let (mut i, mut joined) = (0, false);
    while i < chars.len() {
        let c = chars[i];
        if chars[i..].iter().take(comment.len()).collect::<String>() == comment {
            i = find(&chars, i, "\n").unwrap_or(chars.len());
            continue;
        }
        if !matches!(c, '"' | '\'' | '`') {
            // f"…", r"…" and the like still belong to the text that follows.
            let prefix = c.is_alphabetic()
                && (i..chars.len().min(i + 3))
                    .any(|j| matches!(chars[j], '"' | '\'') && chars[i..j].iter().all(|c| "frbuFRBU".contains(*c)));
            joined &= c.is_whitespace() || matches!(c, '+' | '\\') || prefix;
            i += 1;
            continue;
        }
        let triple = c != '`' && chars[i..].starts_with(&[c, c, c]);
        let width = if triple { 3 } else { 1 };
        let mut text = String::new();
        i += width;
        while i < chars.len() && !(chars[i] == c && (!triple || chars[i..].starts_with(&[c, c, c]))) {
            if chars[i] == '\\' {
                i += 1;
                match chars.get(i) {
                    Some('n') => text.push('\n'),
                    Some(other) => text.push(*other),
                    None => {}
                }
            } else if chars[i] == '\n' && !triple && c != '`' && comment == "#" && !text.contains(' ') {
                // A lone apostrophe somewhere, not a text.
                break;
            } else {
                text.push(chars[i]);
            }
            i += 1;
        }
        i += width;
        match all.last_mut() {
            Some(last) if joined => last.push_str(&text),
            _ => all.push(text),
        }
        joined = true;
    }
    all
}

/// What a step did, as far as Postgres can tell.
pub struct Seen<'a> {
    pub written: &'a BTreeSet<Name>,
    pub read: &'a BTreeSet<Name>,
    pub catalog: &'a Catalog,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Spot {
    Known(Name),
    /// A table that's gone by the time the step is done.
    Passing(Mention),
}

impl Seen<'_> {
    fn known(&self, mention: &Mention) -> Option<Name> {
        if let Some(schema) = &mention.schema {
            let name = Name::new(schema, &mention.name);
            return self.catalog.contains_key(&name).then_some(name);
        }
        let mut same = self.catalog.iter().filter(|(name, _)| name.name == mention.name);
        let mut near =
            same.clone().filter(|(name, thing)| thing.definition.is_some() || self.written.contains(name) || self.read.contains(name));
        match (near.next(), near.next()) {
            (Some((name, _)), None) => Some(name.clone()),
            (None, _) => same.next().filter(|_| same.next().is_none()).map(|(name, _)| name.clone()),
            _ => None,
        }
    }

    /// What someone who reads this view really reads.
    fn behind(&self, name: &Name, found: &mut BTreeSet<Name>) {
        for table in self.catalog.get(name).into_iter().filter(|thing| !thing.stored).flat_map(|thing| &thing.reads) {
            if found.insert(table.clone()) {
                self.behind(table, found);
            }
        }
    }

    /// Whether the step read it. Postgres doesn't count that for a view, but it does for the tables behind it.
    fn was_read(&self, name: &Name, own: bool) -> bool {
        let seen = |name: &Name| self.read.contains(name) || (own && self.written.contains(name));
        if self.catalog.get(name).is_none_or(|thing| thing.definition.is_none() || thing.stored) {
            return seen(name);
        }
        let mut behind = BTreeSet::new();
        self.behind(name, &mut behind);
        behind.is_empty() || behind.iter().any(seen)
    }

    /// What every table and view that the step wrote is made from.
    pub fn parents(&self, said: &Said) -> BTreeMap<Name, Vec<Name>> {
        let spot = |mention: &Mention| self.known(mention).map_or_else(|| Spot::Passing(mention.clone()), Spot::Known);
        let mut code: BTreeMap<Spot, Vec<Spot>> = BTreeMap::new();
        for flow in &said.flows {
            let from = code.entry(spot(&flow.into)).or_default();
            for mention in &flow.from {
                let source = spot(mention);
                if !from.contains(&source) {
                    from.push(source);
                }
            }
        }
        let sources = |table: &Name| -> Option<Vec<Name>> {
            let mut queue = code.get(&Spot::Known(table.clone()))?.clone();
            let (mut done, mut found) = (BTreeSet::new(), Vec::new());
            while let Some(next) = (!queue.is_empty()).then(|| queue.remove(0)) {
                if !done.insert(next.clone()) {
                    continue;
                }
                match &next {
                    Spot::Known(name) if name == table => {}
                    // Code that didn't run this time doesn't count.
                    Spot::Known(name) if self.was_read(name, true) => found.push(name.clone()),
                    Spot::Known(_) => {}
                    Spot::Passing(_) => queue.extend(code.get(&next).cloned().unwrap_or_default()),
                }
            }
            Some(found)
        };

        let mut parents: BTreeMap<Name, Vec<Name>> = BTreeMap::new();
        let (mut placed, mut unsaid) = (BTreeSet::new(), Vec::new());
        for table in self.written {
            let Some(thing) = self.catalog.get(table) else { continue };
            // Postgres knows exactly what a view reads.
            if thing.definition.is_some() {
                placed.extend(thing.reads.iter().cloned());
                parents.insert(table.clone(), thing.reads.iter().cloned().collect());
                continue;
            }
            let found = sources(table);
            if found.is_none() {
                unsaid.push(table.clone());
            }
            let found = found.unwrap_or_default();
            for source in &found {
                placed.insert(source.clone());
                self.behind(source, &mut placed);
            }
            parents.insert(table.clone(), found);
        }
        // What the program looked at before it wrote something. A table that the step also writes only counts
        // when the code says this, because changing rows is reading them too.
        let looked: BTreeSet<Name> = said.looks.iter().filter_map(|mention| self.known(mention)).collect();
        let looked: Vec<Name> = looked.into_iter().filter(|name| self.was_read(name, false)).collect();
        // Someone who looks at a view reads the tables behind it, but it's the view that they use.
        let mut behind = BTreeSet::new();
        for name in &looked {
            self.behind(name, &mut behind);
        }
        let outside = self.read.iter().filter(|name| !self.written.contains(*name) && !behind.contains(*name));
        let outside: Vec<&Name> = outside.chain(looked.iter().filter(|name| !self.read.contains(*name))).collect();
        let give = |parents: &mut BTreeMap<Name, Vec<Name>>, table: &Name, all: &mut dyn Iterator<Item = &Name>| {
            let from = parents.entry(table.clone()).or_default();
            for name in all.filter(|name| *name != table) {
                if !from.contains(name) {
                    from.push(name.clone());
                }
            }
        };
        // Whatever goes through a program on its way isn't in any statement. A table that the code says
        // nothing about can be made from anything that the step read.
        for table in &unsaid {
            give(&mut parents, table, &mut outside.iter().copied().chain(&looked));
        }
        if unsaid.is_empty() {
            let left: Vec<&Name> = outside.iter().copied().filter(|name| !placed.contains(*name)).collect();
            let tables = parents.iter().filter(|(name, _)| self.catalog.get(*name).is_some_and(|thing| thing.definition.is_none()));
            let tables: Vec<(Name, bool)> = tables.map(|(name, from)| (name.clone(), from.is_empty())).collect();
            let bare = tables.iter().any(|(_, bare)| *bare);
            for (table, empty) in tables.iter().filter(|(_, empty)| *empty || !bare) {
                // Its rows came through the program, so from anything that it looked at.
                let looked = if *empty { looked.as_slice() } else { &[] };
                give(&mut parents, table, &mut left.iter().copied().chain(looked));
            }
        }
        parents
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::Thing;

    fn said(sql: &str) -> Vec<String> {
        let name = |m: &Mention| m.schema.iter().map(|s| format!("{s}.")).collect::<String>() + &m.name;
        // The columns of an alias look the same. They never exist as a table.
        let table = |m: &&Mention| m.schema.as_ref().is_none_or(|s| ["raw", "s", "m", "w"].contains(&s.as_str()));
        let mut all = Said::default();
        all.add(sql);
        let line =
            |flow: &Flow| format!("{} < {}", name(&flow.into), flow.from.iter().filter(table).map(name).collect::<Vec<_>>().join(" "));
        all.flows.iter().map(line).collect()
    }

    #[test]
    fn reads_what_goes_where() {
        assert_eq!(said("insert into s.a (id) select o.id from raw.o as o, raw.p join raw.q using (id)"), ["s.a < raw.o raw.p raw.q"]);
        assert_eq!(said("CREATE TABLE IF NOT EXISTS s.a AS SELECT * FROM raw.b"), ["s.a < raw.b"]);
        assert_eq!(
            said("create or replace view m.v as with x as (select * from s.a), y(n) as (select 1) select * from x, y, s.b"),
            ["m.v < s.a s.b"]
        );
        assert_eq!(said("update s.a set n = b.n from raw.b b where b.id = a.id"), ["s.a < raw.b"]);
        assert_eq!(said("merge into s.a using raw.b on a.id = b.id when matched then update set n = 1"), ["s.a < raw.b"]);
        assert_eq!(said("insert into s.a select * from raw.b on conflict (id) do update set n = excluded.n"), ["s.a < raw.b"]);
        assert_eq!(said("delete from s.a where id in (select id from raw.gone)"), ["s.a < raw.gone"]);
        assert_eq!(
            said("truncate table s.a, only s.b cascade; refresh materialized view concurrently m.v"),
            ["s.a < ", "s.b < ", "m.v < "]
        );
        assert_eq!(said("select a into temp t from raw.b"), ["t < raw.b"]);
        assert_eq!(said("alter table s.a_new rename to a; alter table w.a set schema s"), ["s.a < s.a_new", "s.a < w.a"]);
        assert_eq!(said("insert into \"S x\".\"A\"\"b\" select * from RAW.B"), ["S x.A\"b < raw.b"]);
    }

    #[test]
    fn leaves_out_what_only_looks_like_it() {
        for nothing in [
            "select * from raw.a for update",
            "drop table if exists s.a; grant select on s.a to me; comment on table s.a is 'from raw.b'",
            "create index on s.a (id); analyze s.a; copy s.a to stdout",
            "-- insert into s.a select * from raw.b\n/* insert into /* s.a */ select 1 */",
            "select 'insert into s.a select * from raw.b'",
        ] {
            assert_eq!(said(nothing), [""; 0], "{nothing}");
        }
        assert_eq!(said("insert into s.a select 'it''s from raw.x', E'\\' from raw.y' from raw.b -- from raw.z"), ["s.a < raw.b"]);
        assert_eq!(said("insert into s.a select n from generate_series(1, 3) n"), ["s.a < "]);
        // Moved from one table to another.
        assert_eq!(
            said("with moved as (delete from s.a where old returning *) insert into s.b select * from moved join raw.c using (id)"),
            ["s.a < raw.c", "s.b < raw.c s.a"]
        );
        // A column, although the name in front of it is also that of a schema.
        assert_eq!(said("insert into s.a select raw.id, w.id from raw.o as raw join raw.w on true"), ["s.a < raw.o raw.w"]);
    }

    #[test]
    fn reads_psql_commands_and_functions() {
        assert_eq!(said("\\copy raw.o (id, n) from 'o.csv' csv header\ninsert into s.a select * from raw.o;"), ["raw.o < ", "s.a < raw.o"]);
        let function = "create function f() returns void language sql as $body$ insert into s.a select * from raw.b; $body$; select f();";
        assert_eq!(said(function), ["s.a < raw.b"]);
    }

    #[test]
    fn finds_the_sql_in_a_program() {
        let python = r##"
# don't read "this"
SQL = """insert into s.a
select * from raw.b"""
run("insert into s.c "
    f"select {column} "  # it's here
    "from raw.d", 'x')
name = 'it\'s'
"##;
        let found = strings(python, "#");
        assert_eq!(found, ["insert into s.a\nselect * from raw.b", "insert into s.c select {column} from raw.d", "x", "it's"]);
    }

    fn names(all: &[&str]) -> BTreeSet<Name> {
        all.iter().map(|name| Name::read(name)).collect()
    }

    fn parents(written: &[&str], read: &[&str], sql: &str) -> Vec<String> {
        let mut catalog = Catalog::new();
        for name in ["raw.o", "raw.c", "raw.x", "s.o", "s.c", "s.t", "s.v", "s.m"] {
            catalog.insert(Name::read(name), Thing::default());
        }
        catalog.insert(Name::read("s.v"), Thing { definition: Some("…".into()), reads: names(&["s.o"]), ..Thing::default() });
        let stored = Thing { definition: Some("…".into()), stored: true, reads: names(&["raw.x"]), ..Thing::default() };
        catalog.insert(Name::read("s.m"), stored);
        let (written, read) = (names(written), names(read));
        let mut said = Said::default();
        // Every line is a text of its own in the program.
        sql.lines().for_each(|line| said.add(line));
        let found = Seen { written: &written, read: &read, catalog: &catalog }.parents(&said);
        found.iter().map(|(name, from)| format!("{name} < {}", from.iter().map(Name::to_string).collect::<Vec<_>>().join(" "))).collect()
    }

    #[test]
    fn the_code_says_which_table_was_read_for_which() {
        let sql = "insert into s.o select * from raw.o; insert into s.c select * from raw.c join s.o using (id)";
        assert_eq!(parents(&["s.o", "s.c"], &["raw.o", "raw.c"], sql), ["s.c < raw.c s.o", "s.o < raw.o"]);
        // By way of tables that are gone in the end.
        let sql = "create temp table t as select * from raw.o; create table s.o_new as select * from t; alter table s.o_new rename to o";
        assert_eq!(parents(&["s.o"], &["raw.o"], sql), ["s.o < raw.o"]);
        // A materialized view is read itself, so Postgres says whether it was.
        let sql = "insert into s.o select * from s.m join raw.o using (id); insert into s.t select * from s.m";
        assert_eq!(parents(&["s.o", "s.t"], &["s.m", "raw.o"], sql), ["s.o < s.m raw.o", "s.t < s.m"]);
        assert_eq!(
            parents(&["s.t"], &["raw.x"], "insert into s.t select * from s.m; insert into s.t select * from raw.x"),
            ["s.t < raw.x"]
        );
        // Without a schema, and through a view.
        assert_eq!(parents(&["s.t"], &["s.o"], "insert into t select * from v"), ["s.t < s.v"]);
        assert_eq!(parents(&["s.v"], &[], ""), ["s.v < s.o"]);
    }

    #[test]
    fn only_what_postgres_saw_counts() {
        assert_eq!(
            parents(&["s.o"], &["raw.o"], "insert into s.o select * from raw.o; insert into s.o select * from raw.x"),
            ["s.o < raw.o"]
        );
        // The code says nothing about this table, so it can be made from anything the step read.
        assert_eq!(
            parents(&["s.o", "s.c"], &["raw.o", "raw.c"], "insert into s.o select * from raw.o"),
            ["s.c < raw.c raw.o", "s.o < raw.o"]
        );
        // Rows that go through the program: read in one statement and written in another.
        assert_eq!(
            parents(&["s.o", "s.t"], &["raw.o", "raw.c"], "insert into s.o values (1); insert into s.t select * from raw.c"),
            ["s.o < raw.o", "s.t < raw.c"]
        );
        // Read for something that nobody can tell. Leaving it out would hide it.
        assert_eq!(parents(&["s.o"], &["raw.o", "raw.x"], "insert into s.o select * from raw.o"), ["s.o < raw.o raw.x"]);
        // The other half of this code didn't run: the table behind the view wasn't read.
        assert_eq!(parents(&["s.t"], &[], "insert into s.t select * from s.v; insert into s.t values (1)"), ["s.t < "]);
    }

    #[test]
    fn follows_rows_that_go_through_the_program() {
        // Made by the step, and then read by it to make something else.
        let sql = "select * from raw.o\ninsert into s.o values (%s)\nselect * from s.o\ninsert into s.t values (%s)";
        assert_eq!(parents(&["s.o", "s.t"], &["raw.o", "s.o"], sql), ["s.o < raw.o", "s.t < raw.o s.o"]);
        // Nothing says that it was read for something else than changing it.
        let sql = "update s.o set n = 1\ninsert into s.t values (%s)";
        assert_eq!(parents(&["s.o", "s.t"], &["s.o"], sql), ["s.o < ", "s.t < "]);
        // Used twice: by a statement, and by the program.
        let sql = "insert into s.o select * from raw.o\nselect * from raw.o\ninsert into s.t values (%s)";
        assert_eq!(parents(&["s.o", "s.t"], &["raw.o"], sql), ["s.o < raw.o", "s.t < raw.o"]);
        // Counting the rows afterwards doesn't make a table of it.
        let sql = "insert into s.o select * from raw.o\ninsert into s.c select * from raw.c\nselect count(*) from s.o";
        assert_eq!(parents(&["s.o", "s.c"], &["raw.o", "raw.c", "s.o"], sql), ["s.c < raw.c", "s.o < raw.o"]);
        // Rows that move from one table to another.
        let sql = "with moved as (delete from s.o returning *) insert into s.t select * from moved";
        assert_eq!(parents(&["s.o", "s.t"], &["s.o"], sql), ["s.o < ", "s.t < s.o"]);
        // The view, and not what's behind it.
        assert_eq!(parents(&["s.t"], &["s.o"], "select * from s.v"), ["s.t < s.v"]);
    }
}
