//! Where a few words go in the SQL of a model, so that some rows stay out right where they come in. This only knows the simple shape: a
//! query that reads the raw table and puts nothing else next to it. Anything else is for people.

use super::newline;
use crate::jinja::end_of_tag;

/// Words that go on after a table in FROM. When there's anything else, such as a join, it isn't simple any more.
const NEXT: [&str; 11] = ["where", "group", "having", "window", "qualify", "order", "limit", "offset", "union", "intersect", "except"];
/// Words that can come there too, and aren't another name for the table either.
const NO_NAME: [&str; 23] = [
    "join",
    "left",
    "right",
    "inner",
    "outer",
    "full",
    "cross",
    "natural",
    "semi",
    "anti",
    "asof",
    "positional",
    "lateral",
    "on",
    "using",
    "pivot",
    "unpivot",
    "tablesample",
    "sample",
    "at",
    "with",
    "fetch",
    "for",
];

/// Something that goes into a text, and where, in bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub at: usize,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sort {
    Word,
    Open,
    Close,
    /// {{ … }}
    Template,
    /// {% … %}
    Block,
    /// A text, a number or a sign.
    Other,
}

/// A piece of SQL with templates in it. Spaces and comments aren't pieces.
#[derive(Clone, Copy, Debug)]
struct Piece<'a> {
    sort: Sort,
    text: &'a str,
    start: usize,
}

impl Piece<'_> {
    fn end(&self) -> usize {
        self.start + self.text.len()
    }

    fn is(&self, word: &str) -> bool {
        self.sort == Sort::Word && self.text.eq_ignore_ascii_case(word)
    }

    fn any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }
}

fn split(sql: &str) -> Vec<Piece<'_>> {
    let (mut pieces, mut start) = (Vec::new(), 0);
    while let Some(first) = sql[start..].chars().next() {
        let rest = &sql[start..];
        let until = |end: &str| rest[2..].find(end).map_or(rest.len(), |at| 2 + at + end.len());
        let is_part = |c: char| c.is_alphanumeric() || c == '_';
        let (sort, len) = match first {
            _ if first.is_whitespace() => (None, first.len_utf8()),
            _ if rest.starts_with("--") => (None, rest.find('\n').unwrap_or(rest.len())),
            _ if rest.starts_with("/*") => (None, until("*/")),
            _ if rest.starts_with("{#") => (None, until("#}")),
            _ if rest.starts_with("{{") => (Some(Sort::Template), end_of_tag(rest, "}}")),
            _ if rest.starts_with("{%") => (Some(Sort::Block), end_of_tag(rest, "%}")),
            '\'' => (Some(Sort::Other), quoted(rest, first)),
            // A name in quotes. It's never one of the words that this looks for.
            '"' => (Some(Sort::Other), quoted(rest, first)),
            '(' | '[' | '{' => (Some(Sort::Open), 1),
            ')' | ']' | '}' => (Some(Sort::Close), 1),
            _ if is_part(first) => {
                let sort = if first.is_ascii_digit() { Sort::Other } else { Sort::Word };
                (Some(sort), rest.find(|c| !is_part(c)).unwrap_or(rest.len()))
            }
            _ => (Some(Sort::Other), first.len_utf8()),
        };
        pieces.extend(sort.map(|sort| Piece { sort, text: &rest[..len], start }));
        start += len;
    }
    pieces
}

/// How long something in quotes is. A template in there can have quotes of its own.
fn quoted(text: &str, quote: char) -> usize {
    let mut at = 1;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        at += match c {
            _ if rest.starts_with("{{") => end_of_tag(rest, "}}"),
            _ if c == quote && !rest[1..].starts_with(quote) => return at + 1,
            _ if c == quote => 2,
            _ => c.len_utf8(),
        };
    }
    text.len()
}

/// What a template calls, if that's all it does, and the names that it gives: ref or source, and what's in quotes behind that.
fn call(template: &str) -> Option<Vec<&str>> {
    fn name(text: &str) -> Option<&str> {
        let text = text.trim();
        let quote = text.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        text[1..].strip_suffix(quote).filter(|name| !name.contains(['\'', '"', '\\']))
    }
    let inside = template.strip_prefix("{{")?.strip_suffix("}}")?;
    let inside = inside.strip_prefix(['-', '+']).unwrap_or(inside);
    let inside = inside.strip_suffix(['-', '+']).unwrap_or(inside).trim();
    let (what, rest) = inside.split_once('(')?;
    let names = rest.strip_suffix(')')?.split(',').map(name);
    [Some(what.trim_end())].into_iter().chain(names).collect()
}

/// The one place where a model reads a table.
struct Entrance<'a> {
    sql: &'a str,
    pieces: Vec<Piece<'a>>,
    /// Which piece is the FROM.
    from: usize,
    /// The first piece behind the table and its other name.
    next: usize,
}

impl<'a> Entrance<'a> {
    /// `table` is what its template calls, such as ["source", "shop", "orders"].
    fn find(sql: &'a str, table: &[&str]) -> Option<Self> {
        let pieces = split(sql);
        let mut all = (0..pieces.len()).filter(|i| pieces[*i].sort == Sort::Template && call(pieces[*i].text).is_some_and(|c| c == table));
        let (at, None) = (all.next()?, all.next()) else { return None };
        let from = at.checked_sub(1).filter(|i| pieces[*i].is("from"))?;
        let is_name = |i: usize| {
            let named = |piece: &&Piece| match piece.sort {
                Sort::Word => !piece.any(&NEXT) && !piece.any(&NO_NAME),
                Sort::Other => piece.text.starts_with('"'),
                _ => false,
            };
            pieces.get(i).filter(named).is_some()
        };
        let next = match pieces.get(at + 1) {
            Some(piece) if piece.is("as") => is_name(at + 2).then_some(at + 3)?,
            _ if is_name(at + 1) => at + 2,
            _ => at + 1,
        };
        let is_simple = pieces.get(next).is_none_or(|piece| piece.sort == Sort::Close || piece.any(&NEXT));
        is_simple.then_some(Self { sql, pieces, from, next })
    }

    /// Some words the way this file writes them.
    fn spell(&self, words: &str) -> String {
        let is_loud = self.pieces[self.from].text.chars().all(|c| c.is_ascii_uppercase());
        if is_loud { words.to_uppercase() } else { words.into() }
    }

    /// The line that this is in, up to there.
    fn before(&self, at: usize) -> &'a str {
        &self.sql[self.sql[..at].rfind('\n').map_or(0, |line| line + 1)..at]
    }

    fn indent(&self, at: usize) -> &'a str {
        let line = self.before(at);
        &line[..line.len() - line.trim_start().len()]
    }

    /// Puts some words behind a piece. Each of them gets a line of its own, unless there's something else behind it on the same line.
    fn behind(&self, piece: &Piece, words: &[String], indent: &str) -> Slot {
        let rest = self.sql[piece.end()..].split('\n').next().unwrap_or_default();
        let rest = rest.strip_suffix('\r').unwrap_or(rest);
        if !rest.trim().is_empty() && !rest.trim_start().starts_with("--") {
            return Slot { at: piece.end(), text: words.iter().map(|words| format!(" {}", words.trim_start())).collect() };
        }
        let newline = newline(self.sql);
        Slot { at: piece.end() + rest.len(), text: words.iter().map(|words| format!("{newline}{indent}{words}")).collect() }
    }
}

/// Which rows stay out: the ones with one of these values in a column, or the ones where it's empty when there are none. Both are SQL.
#[derive(Clone, Debug)]
pub struct Unwanted {
    pub column: String,
    pub values: Vec<String>,
}

/// Leaves rows out of the only query that reads a table.
pub fn leave_out(sql: &str, table: &[&str], unwanted: &Unwanted) -> Option<Slot> {
    let entrance = Entrance::find(sql, table)?;
    let Entrance { pieces, from, next, .. } = &entrance;
    let column = &unwanted.column;
    let conditions: Vec<String> = match &unwanted.values[..] {
        [] => vec![format!("{column} {}", entrance.spell("is not null"))],
        // Rows without a value stay. And the next wrong value isn't in here, so people still hear about that.
        values => values.iter().map(|value| format!("{column} {} {value}", entrance.spell("is distinct from"))).collect(),
    };
    let and = entrance.spell("and");
    let Some(start) = pieces.get(*next).filter(|piece| piece.is("where")) else {
        let first = format!("{} {}", entrance.spell("where"), conditions[0]);
        let words: Vec<String> =
            [first].into_iter().chain(conditions[1..].iter().map(|condition| format!("  {and} {condition}"))).collect();
        return Some(entrance.behind(&pieces[next - 1], &words, entrance.indent(pieces[*from].start)));
    };
    // Behind the condition that's there already, if that's one that can be followed by another.
    let (mut depth, mut last) = (0_usize, *next);
    for (i, piece) in pieces.iter().enumerate().skip(next + 1) {
        match piece.sort {
            Sort::Block => return None,
            Sort::Close if depth == 0 => break,
            Sort::Close => depth -= 1,
            Sort::Open => depth += 1,
            Sort::Word if depth == 0 && piece.is("or") => return None,
            Sort::Word if depth == 0 && piece.any(&NEXT) => break,
            Sort::Other if piece.text == ";" => return None,
            _ => {}
        }
        last = i;
    }
    let own = &pieces[last];
    if last == *next {
        return None;
    }
    let line = entrance.before(own.start);
    let goes_on = line.trim_start().get(..4).is_some_and(|word| word.trim_end().eq_ignore_ascii_case("and"));
    let is_alone = entrance.before(start.start).trim().is_empty();
    let words: Vec<String> = conditions.iter().map(|condition| format!("{and} {condition}")).collect();
    if !is_alone && !goes_on {
        // It's all on one line, so this is too.
        let slot = Slot { at: own.end(), text: words.iter().map(|words| format!(" {words}")).collect() };
        return Some(slot);
    }
    let indent = if goes_on { entrance.indent(own.start).to_string() } else { format!("{}  ", entrance.indent(start.start)) };
    Some(entrance.behind(own, &words, &indent))
}

/// Takes rows that are exactly the same only once, in the only query that reads a table.
pub fn only_once(sql: &str, table: &[&str]) -> Option<Slot> {
    let entrance = Entrance::find(sql, table)?;
    let (pieces, mut depth) = (&entrance.pieces, 0_usize);
    for i in (0..entrance.from).rev() {
        let piece = &pieces[i];
        match piece.sort {
            Sort::Close => depth += 1,
            Sort::Open if depth == 0 => return None,
            Sort::Open => depth -= 1,
            // What's in front of these is another query.
            Sort::Word if depth == 0 && piece.any(&["union", "intersect", "except"]) => return None,
            Sort::Word if depth == 0 && piece.is("select") => {
                // It can also be there only sometimes, in a block.
                let first = pieces[i + 1..].iter().find(|piece| piece.sort != Sort::Block);
                let is_free = first.is_some_and(|piece| !piece.any(&["distinct", "all"]));
                return is_free.then(|| Slot { at: piece.end(), text: format!(" {}", entrance.spell("distinct")) });
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDERS: [&str; 3] = ["source", "shop", "orders"];

    fn put(sql: &str, slot: Option<Slot>) -> Option<String> {
        slot.map(|Slot { at, text }| format!("{}{text}{}", &sql[..at], &sql[at..]))
    }

    fn without(sql: &str, values: &[&str]) -> Option<String> {
        let unwanted = Unwanted { column: "city".into(), values: values.iter().map(|value| value.to_string()).collect() };
        put(sql, leave_out(sql, &ORDERS, &unwanted))
    }

    #[test]
    fn rows_stay_out_where_they_come_in() {
        let from = "from {{ source('shop', 'orders') }}";
        for (sql, expected) in [
            (format!("select *\n{from}\n"), format!("select *\n{from}\nwhere city is distinct from 'x'\n")),
            (format!("select *\n{from}"), format!("select *\n{from}\nwhere city is distinct from 'x'")),
            // The way that dbt's own guide does it.
            (
                format!("with source as (\n\n    select * {from}\n\n),\nb as (select 1)\nselect * from source\n"),
                format!(
                    "with source as (\n\n    select * {from}\n    where city is distinct from 'x'\n\n),\nb as (select 1)\nselect * from source\n"
                ),
            ),
            (
                format!("with source as (select * {from})\nselect * from source"),
                format!("with source as (select * {from} where city is distinct from 'x')\nselect * from source"),
            ),
            // With another name, and a comment behind it.
            (
                format!("select o.id\n  {from} as o -- the shop\ngroup by 1\n"),
                format!("select o.id\n  {from} as o -- the shop\n  where city is distinct from 'x'\ngroup by 1\n"),
            ),
            (format!("select 1 {from} \"o\"\n"), format!("select 1 {from} \"o\"\nwhere city is distinct from 'x'\n")),
            ("SELECT *\nFROM {{source(\"shop\",\"orders\")}} o\nORDER BY 1".into(), {
                "SELECT *\nFROM {{source(\"shop\",\"orders\")}} o\nWHERE city IS DISTINCT FROM 'x'\nORDER BY 1".into()
            }),
            // Behind a condition that's there already.
            (format!("select *\n{from}\nwhere a > 1\n"), format!("select *\n{from}\nwhere a > 1\n  and city is distinct from 'x'\n")),
            (
                format!("select *\n{from}\nwhere a > 1\n    and (b or c) -- why\n\nlimit 5"),
                format!("select *\n{from}\nwhere a > 1\n    and (b or c) -- why\n    and city is distinct from 'x'\n\nlimit 5"),
            ),
            (
                format!("select * from (select * {from} where a = ')' and b) as t"),
                format!("select * from (select * {from} where a = ')' and b and city is distinct from 'x') as t"),
            ),
            (format!("select *\r\n{from}\r\n"), format!("select *\r\n{from}\r\nwhere city is distinct from 'x'\r\n")),
            // Only the one that's really read.
            (
                format!("-- {from}\n/* {from} */ {{# {from} #}}\nselect '{{{{ source('shop', 'orders') }}}}' {from}\n"),
                format!(
                    "-- {from}\n/* {from} */ {{# {from} #}}\nselect '{{{{ source('shop', 'orders') }}}}' {from}\nwhere city is distinct from 'x'\n"
                ),
            ),
        ] {
            assert_eq!(without(&sql, &["'x'"]).as_deref(), Some(expected.as_str()), "{sql}");
        }
        let sql = format!("select *\n{from}\n");
        assert_eq!(without(&sql, &[]).unwrap(), format!("select *\n{from}\nwhere city is not null\n"));
        assert_eq!(
            without(&sql, &["1", "2"]).unwrap(),
            format!("select *\n{from}\nwhere city is distinct from 1\n  and city is distinct from 2\n")
        );
    }

    #[test]
    fn what_is_not_simple_is_for_people() {
        let from = "from {{ source('shop', 'orders') }}";
        for sql in [
            "select 1".to_string(),
            "select * from {{ source('shop', 'other') }}".into(),
            "select * from {{ ref('orders') }}".into(),
            "select * from {{ source('shop', name) }}".into(),
            "select * from {{ source('shop', 'orders') | upper }}".into(),
            "select * from a join {{ source('shop', 'orders') }} using (id)".into(),
            format!("select * {from} union all select * {from}"),
            format!("select * {from} join b using (id)"),
            format!("select * {from} as o left join b using (id)"),
            format!("select * {from}, b"),
            format!("select * {from} tablesample 5"),
            format!("select * {from}\n{{% if is_incremental() %}}where a{{% endif %}}"),
            format!("select * {from} where a {{% if b %}}and c{{% endif %}}"),
            format!("select * {from} where a or b"),
            format!("select * {from} where"),
            format!("select * {from} where a;"),
        ] {
            assert_eq!(without(&sql, &["'x'"]), None, "{sql}");
        }
    }

    #[test]
    fn the_same_row_only_comes_in_once() {
        let from = "from {{ source('shop', 'orders') }}";
        for (sql, expected) in [
            (format!("select\n    id,\n    (select 1) as b\n{from}\n"), format!("select distinct\n    id,\n    (select 1) as b\n{from}\n")),
            (format!("with a as (SELECT * FROM{}) select * from a", &from[4..]), {
                format!("with a as (SELECT DISTINCT * FROM{}) select * from a", &from[4..])
            }),
            // Only the query that reads it.
            (format!("select 1 as id union all select id {from}"), format!("select 1 as id union all select distinct id {from}")),
            (format!("select {{% for a in b %}} {{{{ a }}}}, {{% endfor %}} id {from}"), {
                format!("select distinct {{% for a in b %}} {{{{ a }}}}, {{% endfor %}} id {from}")
            }),
        ] {
            assert_eq!(put(&sql, only_once(&sql, &ORDERS)).as_deref(), Some(expected.as_str()), "{sql}");
        }
        for sql in [
            format!("select distinct id {from}"),
            format!("select id {from} join b using (id)"),
            from.to_string(),
            // This one has no SELECT of its own.
            format!("select * from other union all {from}"),
            // Sometimes it's there already.
            format!("select {{% if var('once', false) %}}distinct{{% endif %}} id {from}"),
        ] {
            assert_eq!(only_once(&sql, &ORDERS), None, "{sql}");
        }
    }
}
