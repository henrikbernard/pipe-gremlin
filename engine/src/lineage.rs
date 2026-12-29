//! Which table is made from which, inside a step.
//!
//! Postgres knows which tables a step read and which ones it wrote, but not what went where. The SQL in the
//! code says that. It's only ever used to narrow down what Postgres saw, never to add something to it.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ops::Range,
};

use crate::postgres::{Catalog, Name, Thing};

/// Whether this name is somewhere in the text. Without quotes, Postgres doesn't care about capitals.
pub fn has_name(text: &str, name: &str) -> bool {
    let (text, name) = (text.as_bytes(), name.as_bytes());
    let Some(first) = name.first() else { return true };
    // There can be a lot of text, and hardly anything in it starts with the right letter.
    text.windows(name.len()).any(|part| part[0].eq_ignore_ascii_case(first) && part.eq_ignore_ascii_case(name))
}

/// Whether some SQL uses this word itself, so not only in a comment or a text. With () behind it, it has to be a function.
pub fn uses_word(sql: &str, word: &str) -> bool {
    let (word, is_call) = word.strip_suffix("()").map_or((word, false), |word| (word, true));
    let is_it = |after: &[Token]| after[0].is(word) && (!is_call || after.get(1) == Some(&Token::Sign('(')));
    split(sql).iter().any(|tokens| (0..tokens.len()).any(|at| is_it(&tokens[at..])))
}

/// The way some SQL calls a table.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mention {
    pub schema: Option<String>,
    pub name: String,
}

impl Mention {
    /// Whether it can mean this table.
    pub fn is(&self, name: &Name) -> bool {
        self.name == name.name && self.schema.as_ref().is_none_or(|schema| *schema == name.schema)
    }

    /// Whether it means a query with this name.
    fn means(&self, query: &str) -> bool {
        self.schema.is_none() && self.name == query
    }

    /// Whether they can mean the same table.
    fn may_be(&self, other: &Self) -> bool {
        self.name == other.name && self.schema.iter().zip(&other.schema).all(|(one, other)| one == other)
    }
}

/// A statement that puts rows in a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    pub into: Mention,
    pub from: Vec<Mention>,
    /// Whether it says where all those rows come from. A program can leave that open, such as INSERT INTO marts.a {query}.
    /// None when it only takes rows away.
    says: Option<bool>,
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
    /// What's read by statements that only read. A program can put that anywhere. With whether all that it asks is how far
    /// the table got, before anything goes in there.
    pub looks: Vec<(Mention, bool)>,
    /// Every table that a query takes something from, and whether all that it asks is how many rows there are, or how far the
    /// table got. The name is empty when the code leaves it open, such as FROM marts.{table}.
    asks: Vec<(Mention, bool)>,
    /// Every table that it adds rows to, with the columns if it names them.
    fills: Vec<(Mention, Option<BTreeSet<String>>)>,
    /// Whether it sets a counter itself. Then a used one doesn't mean that Postgres gave out the numbers.
    pub sets_counters: bool,
    /// Where it switches off the rules between tables for a while. None means everywhere, or that it doesn't say where.
    lawless: Vec<Option<Mention>>,
}

impl Said {
    /// The columns of this table that it fills. None if it doesn't name them every time.
    pub fn columns(&self, name: &Name) -> Option<BTreeSet<String>> {
        let mut fills = self.fills.iter().filter(|(table, _)| table.is(name)).map(|(_, columns)| columns.clone()).peekable();
        fills.peek()?;
        fills.collect::<Option<Vec<_>>>().map(|all| all.into_iter().flatten().collect())
    }

    /// Whether it switches off the rules of this table for a while.
    pub fn breaks_rules(&self, name: &Name) -> bool {
        self.lawless.iter().any(|table| table.as_ref().is_none_or(|table| table.is(name)))
    }

    /// Whether it only counts the rows of this table, or looks up how far it got. Then it makes nothing from them.
    pub fn only_counts(&self, name: &Name) -> bool {
        let all = |fits: &dyn Fn(&Mention) -> bool| -> Vec<bool> {
            self.asks.iter().filter(|(table, _)| fits(table)).map(|(_, only)| *only).collect()
        };
        let mut asks = all(&|table| table.is(name));
        // A program can also go through a list of tables.
        if asks.is_empty() {
            asks = all(&|table| table.name.is_empty() && table.schema.as_ref().is_none_or(|schema| *schema == name.schema));
        }
        !asks.is_empty() && asks.into_iter().all(|only| only)
    }

    /// Whether a query in here takes something from this table.
    pub fn takes(&self, name: &Name) -> bool {
        self.asks.iter().any(|(table, _)| table.is(name))
    }

    /// Whether it says where all the rows of this table come from.
    pub fn explains(&self, name: &Name) -> bool {
        let mut all = self.flows.iter().filter(|flow| flow.into.is(name)).filter_map(|flow| flow.says).peekable();
        all.peek().is_some() && all.all(|says| says)
    }

    /// Whether a table takes from another one before anything new goes in there, for as far as that goes in `filled`. That's the
    /// other one itself, or a table behind it.
    pub fn takes_old(&self, into: &Name, from: &Name, filled: &Name) -> bool {
        let first = self.flows.iter().position(|flow| flow.says.is_some() && flow.into.is(filled));
        let last = self.flows.iter().rposition(|flow| flow.into.is(into) && flow.from.iter().any(|table| table.is(from)));
        last.zip(first).is_some_and(|(last, first)| last < first)
    }

    pub fn of(sql: &str) -> Self {
        let mut said = Self::default();
        said.add(sql);
        said
    }

    pub fn add(&mut self, sql: &str) {
        for statement in split(sql) {
            for token in &statement {
                if let Token::Inner(code) = token {
                    self.add(code);
                    // That can put queries together itself, such as EXECUTE format('…').
                    let queries = strings(code, "--").into_iter().flat_map(|sql| split(&sql));
                    self.asks.extend(queries.flat_map(|query| asks(&query, &targets(&query).1)));
                }
            }
            let says =
                |words: &[&str]| statement.windows(words.len()).any(|part| part.iter().zip(words).all(|(token, word)| token.is(word)));
            self.sets_counters |= says(&["setval"]);
            // It's also how someone switches them on again. To Postgres, "local" is another word for "origin" here.
            if let Some(at) = statement.iter().position(|token| token.is("session_replication_role")) {
                let on = statement[at..].iter().any(|token| token.any(&["origin", "local", "default"]));
                if !on && !statement[..at].iter().any(|token| token.any(&["reset", "show"])) {
                    self.lawless.push(None);
                }
            }
            if says(&["disable", "trigger", "all"]) {
                let start = statement.iter().take_while(|token| !token.is("alter")).count();
                let start = start + statement[start..].iter().take_while(|t| t.any(&["alter", "table", "if", "exists", "only"])).count();
                let whole = |next: usize| statement.get(next).is_some_and(|token| token.is("disable") || *token == Token::Sign('*'));
                self.lawless.push(name(&statement, start).filter(|(_, next)| whole(*next)).map(|(table, _)| table));
            }
            self.fills.extend(fills(&statement));
            let (mut flows, places) = targets(&statement);
            let asks = asks(&statement, &places);
            if !statement[0].is("truncate") && !moves_nothing(&statement) {
                let open = asks.iter().any(|(table, only)| table.name.is_empty() && !only);
                let says = !open && statement.iter().any(|token| token.any(&["select", "values", "set"]));
                // One statement can take rows away here and add them there.
                let takes_away = |table: &Mention| {
                    let here = |at: &&usize| name(&statement, **at).is_some_and(|(other, _)| other == *table);
                    let verb = |at: &usize| statement[..*at].iter().rfind(|token| token.any(&["insert", "update", "delete", "into"]));
                    places.iter().filter(here).any(|at| verb(at).is_some_and(|verb| verb.is("delete")))
                };
                flows.iter_mut().filter(|flow| !takes_away(&flow.into)).for_each(|flow| flow.says = Some(says));
            }
            self.asks.extend(asks);
            let reads = statement[0].any(&["select", "with"]) || statement[0] == Token::Sign('(');
            if !flows.is_empty() {
                self.flows.extend(flows);
            } else if reads && !moves_nothing(&statement) {
                let filled = |table: &Mention| {
                    let mut flows = self.flows.iter().filter(|flow| !flow.from.is_empty()).map(|flow| &flow.into);
                    flows.any(|other| other.may_be(table)) || self.fills.iter().any(|(other, _)| other.may_be(table))
                };
                let far = asks_how_far(&statement);
                let looks = sources(&statement, &HashSet::new()).into_iter().map(|table| {
                    let only = far && !filled(&table);
                    (table, only)
                });
                self.looks.extend(looks);
            }
        }
    }
}

/// The tables that a statement adds rows to, with the columns if it names them.
fn fills(tokens: &[Token]) -> Vec<(Mention, Option<BTreeSet<String>>)> {
    let copies = tokens[0].is("copy");
    let places = (1..tokens.len()).filter(|i| (copies && *i == 1) || (*i > 1 && tokens[i - 1].is("into") && tokens[i - 2].is("insert")));
    let fill = |start: usize| {
        let (table, mut next) = name(tokens, start)?;
        if tokens.get(next).is_some_and(|token| token.is("as")) {
            next += 2;
        }
        let end = if tokens.get(next) == Some(&Token::Sign('(')) { close(tokens, next) } else { next };
        if copies && !tokens.get(end).is_some_and(|token| token.is("from")) {
            return None;
        }
        // Anything else between those brackets is a query, or something that a program still has to fill in.
        let list = tokens.get(next + 1..end.saturating_sub(1)).unwrap_or_default();
        let named = list.iter().enumerate().map(|(i, token)| match token {
            Token::Word(column) if i % 2 == 0 => Some(Some(column.clone())),
            Token::Sign(',') if i % 2 == 1 => Some(None),
            _ => None,
        });
        let columns: Option<Vec<Option<String>>> = named.collect();
        Some((table, columns.map(|all| all.into_iter().flatten().collect::<BTreeSet<_>>()).filter(|all| !all.is_empty())))
    };
    places.filter_map(fill).collect()
}

/// The tables that a statement puts rows in, and where it gets them. Also the places where it names the first.
fn targets(tokens: &[Token]) -> (Vec<Flow>, HashSet<usize>) {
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
        let Some((old, next)) = name(tokens, start) else { return Default::default() };
        let new = match at(next + 2) {
            Some(Token::Word(new)) if is(next, "rename") && is(next + 1, "to") => Mention { name: new.clone(), ..old.clone() },
            Some(Token::Word(schema)) if is(next, "set") && is(next + 1, "schema") => {
                Mention { schema: Some(schema.clone()), ..old.clone() }
            }
            _ => return Default::default(),
        };
        return (vec![Flow { into: new, from: vec![old], says: None }], HashSet::new());
    }
    if at(0).is_some_and(|first| first.any(&["drop", "grant", "revoke", "comment", "analyze", "vacuum", "lock", "reindex", "cluster"])) {
        return Default::default();
    }

    // It can empty several at once.
    if is(0, "truncate") {
        let mut start = skip(1, &["table", "only"]);
        let mut emptied = Vec::new();
        while let Some((into, next)) = name(tokens, start) {
            emptied.push(Flow { into, from: Vec::new(), says: None });
            if at(next) != Some(&Token::Sign(',')) {
                break;
            }
            start = skip(next + 1, &["only"]);
        }
        return (emptied, HashSet::new());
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
        return Default::default();
    }
    let from = if moves_nothing(tokens) { Vec::new() } else { sources(tokens, &places) };
    if !tokens.iter().any(|token| token.is("returning")) {
        inner.clear();
    }
    let flow = |into: Mention| {
        // The rows that it deletes there can go on to another table.
        let passed = inner.iter().filter(|mention| !inner.contains(&into) && !from.contains(mention));
        Flow { from: from.iter().chain(passed).filter(|mention| **mention != into).cloned().collect(), into, says: None }
    };
    (targets.into_iter().map(flow).collect(), places)
}

/// The tables that a statement reads. At these places are the ones that it writes.
fn sources(tokens: &[Token], places: &HashSet<usize>) -> Vec<Mention> {
    let (inside, mut from) = (queries(tokens), Vec::new());
    for (_, mention) in mentions(tokens, places) {
        if !from.contains(&mention) && !inside.iter().any(|(name, _)| mention.means(name)) {
            from.push(mention);
        }
    }
    from
}

/// The queries that have a name that only means something in this statement: WITH … AS (…).
fn queries(tokens: &[Token]) -> Vec<(&str, Range<usize>)> {
    let query = |i: usize| {
        let Token::Word(name) = &tokens[i] else { return None };
        let next = if tokens.get(i + 1) == Some(&Token::Sign('(')) { close(tokens, i + 1) } else { i + 1 };
        let first = i > 0 && (tokens[i - 1].any(&["with", "recursive"]) || tokens[i - 1] == Token::Sign(','));
        if !first || !tokens.get(next).is_some_and(|token| token.is("as")) {
            return None;
        }
        let start = next + 1 + tokens[next + 1..].iter().take_while(|token| token.any(&["not", "materialized"])).count();
        (tokens.get(start) == Some(&Token::Sign('('))).then(|| (name.as_str(), start..close(tokens, start)))
    };
    (0..tokens.len()).filter_map(query).collect()
}

/// Where a statement names what it reads. That can also be a query with a name.
fn mentions(tokens: &[Token], places: &HashSet<usize>) -> Vec<(usize, Mention)> {
    let at = |i: usize| tokens.get(i);
    let is = |i: usize, word: &str| at(i).is_some_and(|token| token.is(word));
    let skip = |mut i: usize, words: &[&str]| {
        while at(i).is_some_and(|token| token.any(words)) {
            i += 1;
        }
        i
    };
    let mut from: Vec<(usize, Mention)> = Vec::new();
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
                from.push((start, mention));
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
                from.push((i, mention));
            }
            i = next.max(i + 1);
        } else {
            i += 1;
        }
    }
    from
}

/// Every table that a statement takes something from, and whether all that it does with that is counting.
fn asks(tokens: &[Token], places: &HashSet<usize>) -> Vec<(Mention, bool)> {
    // A program says other things as well, such as "12 rows from {table}".
    let takes = tokens[0].any(&["insert", "update", "delete", "merge", "copy"]) || tokens.iter().any(|token| token.is("select"));
    if !takes || moves_nothing(tokens) {
        return Vec::new();
    }
    let (mut counts, queries, all) = (counts(tokens), queries(tokens), mentions(tokens, places));
    let mut written = Vec::new();
    // What's in a query with a name is only counted when that's all that happens to it further on.
    for (query, inside) in queries.iter().rev() {
        let mut uses = all.iter().filter(|(_, table)| table.means(query)).peekable();
        if uses.peek().is_none() || !uses.all(|(place, _)| counts.iter().any(|query| query.contains(place))) {
            continue;
        }
        // When that puts rows in a table, those are what's counted, and not the rows that they're made from.
        let into: Vec<Mention> = places.iter().filter(|at| inside.contains(at)).filter_map(|at| Some(name(tokens, *at)?.0)).collect();
        if into.is_empty() {
            counts.push(inside.clone());
        }
        written.extend(into);
    }
    let tables = all.into_iter().filter(|(_, table)| !queries.iter().any(|(query, _)| table.means(query)));
    let only = |place: usize| counts.iter().any(|query| query.contains(&place));
    let read = tables.chain(gaps(tokens)).map(|(place, table)| (table, only(place)));
    read.chain(written.into_iter().map(|table| (table, true))).collect()
}

/// The queries that only ask how many rows there are, or what the first or the last is, from their FROM on. Whatever is inside
/// those only helps with that.
fn counts(tokens: &[Token]) -> Vec<Range<usize>> {
    // These make something of what's in the rows.
    let adds =
        ["sum", "avg", "string_agg", "array_agg", "json_agg", "jsonb_agg", "json_object_agg", "jsonb_object_agg", "bool_and", "bool_or"];
    let is_query = |i: usize| tokens[i] == Token::Sign('(') && tokens.get(i + 1).is_some_and(|token| token.any(&["select", "with"]));
    // SUM(CASE WHEN … THEN 1 ELSE 0 END) counts as well.
    let is_flag = |i: usize| {
        let inside = &tokens[i..close(tokens, i)];
        let is_number = |token: &Token| matches!(token, Token::Sign('0' | '1'));
        inside.get(1).is_some_and(|token| token.is("case"))
            && inside.windows(2).all(|pair| !pair[0].any(&["then", "else"]) || is_number(&pair[1]))
    };
    let query = |start: usize| {
        let (mut from, mut count, mut other) = (None, false, false);
        let (mut i, mut depth) = (start + 1, 0);
        while i < tokens.len() {
            match &tokens[i] {
                Token::Sign('(') if is_query(i) => {
                    i = close(tokens, i);
                    continue;
                }
                Token::Sign('(') if from.is_none() => {
                    let sum = tokens[i - 1].is("sum") && is_flag(i);
                    count |= sum || tokens[i - 1].any(&["count", "max", "min"]);
                    other |= !sum && tokens[i - 1].any(&adds);
                    depth += 1;
                }
                Token::Sign('(') => depth += 1,
                Token::Sign(')') if depth > 0 => depth -= 1,
                Token::Sign(')') => break,
                token if from.is_none() && token.is("over") => other = true,
                token if depth == 0 && token.any(&["union", "except", "intersect"]) => break,
                token if depth == 0 && token.is("group") => other = true,
                token if depth == 0 && token.is("from") => from = from.or(Some(i)),
                _ => {}
            }
            i += 1;
        }
        from.filter(|_| count && !other).map(|from| from..i)
    };
    (0..tokens.len()).filter(|i| tokens[*i].is("select")).filter_map(query).collect()
}

/// Where a statement reads a table without a name. A program fills that in, or adds it at the end.
fn gaps(tokens: &[Token]) -> Vec<(usize, Mention)> {
    let mut found = Vec::new();
    // For every bracket that's still open, whether there's a query in it. In a function, FROM means something else.
    let mut open: Vec<bool> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        match token {
            Token::Sign('(') => open.push(tokens.get(i + 1).is_some_and(|token| token.any(&["select", "with"]))),
            Token::Sign(')') => {
                open.pop();
            }
            _ => {}
        }
        let copy = tokens[0].is("copy") && open.is_empty();
        let copies = copy && i == 0 && tokens.iter().any(|token| token.is("to"));
        let other = i > 0 && tokens[i - 1].any(&["delete", "distinct"]);
        let reads = !copy && !other && token.any(&["from", "join", "using"]) && open.last().is_none_or(|query| *query);
        if !copies && !reads {
            continue;
        }
        let start = i + 1 + tokens[i + 1..].iter().take_while(|token| token.any(&["only", "lateral"])).count();
        let schema = match name(tokens, start) {
            // Such as marts.{table}, and "marts"."{table}".
            Some((table, next)) if tokens.get(next) == Some(&Token::Sign('.')) => Some(table.name),
            Some((table, _)) if table.name.contains('{') => table.schema,
            None if tokens.get(start) != Some(&Token::Sign('(')) => None,
            _ => continue,
        };
        found.push((i, Mention { schema: schema.filter(|schema| !schema.contains('{')), name: String::new() }));
    }
    found
}

/// Whether a statement only makes a table. It can name another one to look like, also with a query that finds nothing.
fn moves_nothing(tokens: &[Token]) -> bool {
    let has = |words: &[&str]| tokens.iter().any(|token| token.any(words));
    let mut depth = 0;
    let query = tokens.iter().any(|token| {
        match token {
            Token::Sign('(') => depth += 1,
            Token::Sign(')') => depth -= 1,
            _ => {}
        }
        depth == 0 && token.is("as")
    });
    // A piece of a table has the rows of that table.
    if tokens[0].is("create") && !query && !has(&["partition"]) {
        return true;
    }
    let end = tokens.iter().rposition(|token| *token != Token::Sign(')')).map_or(tokens, |last| &tokens[..=last]);
    let nothing = match end {
        [.., with, no, data] if with.is("with") && no.is("no") && data.is("data") => true,
        [.., when, never] if when.is("where") && never.is("false") => true,
        [.., limit, Token::Sign('0')] if limit.is("limit") => true,
        [.., when, Token::Sign(one), Token::Sign('='), Token::Sign(other)] if when.is("where") => {
            one.is_ascii_digit() && other.is_ascii_digit() && one != other
        }
        _ => false,
    };
    nothing && !has(&["union", "except", "intersect"])
}

/// Whether all that a query asks is how far a table got: the newest row in it, or the first and the last.
fn asks_how_far(tokens: &[Token]) -> bool {
    let has = |words: &[&str]| tokens.iter().any(|token| token.any(words));
    if !tokens[0].is("select") || has(&["group", "over", "union"]) {
        return false;
    }
    if let [.., limit, Token::Sign('1')] = tokens {
        return limit.is("limit") && has(&["order"]);
    }
    let (mut depth, mut columns) = (0, vec![false]);
    for (i, token) in tokens.iter().enumerate().skip(1) {
        match token {
            Token::Sign('(') => depth += 1,
            Token::Sign(')') => depth -= 1,
            Token::Sign(',') if depth == 0 => columns.push(false),
            token if depth == 0 && token.is("from") => break,
            token if token.any(&["max", "min"]) && tokens.get(i + 1) == Some(&Token::Sign('(')) => {
                columns.pop();
                columns.push(true);
            }
            _ => {}
        }
    }
    columns.into_iter().all(|far| far)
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
            // The others come after a query, such as \gset, and end that.
            '\\' if at_start || next.is_some_and(char::is_alphabetic) => {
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
    /// What a step that brings data in only knows from the last run: the tables that it fills itself, or that are filled
    /// after it. It looks there to see how far it got, so that says which rows it takes, and not where they come from.
    pub memory: &'a BTreeSet<Name>,
}

/// The tables that someone who reads this view really reads.
pub fn behind(catalog: &Catalog, name: &Name, found: &mut BTreeSet<Name>) {
    for table in catalog.get(name).into_iter().filter(|thing| !thing.has_rows()).flat_map(|thing| &thing.reads) {
        if found.insert(table.clone()) {
            behind(catalog, table, found);
        }
    }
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

    /// Whether it's one of these tables, or a view that shows something of them.
    fn shows(&self, name: &Name, tables: &BTreeSet<Name>) -> bool {
        let mut all = BTreeSet::from([name.clone()]);
        behind(self.catalog, name, &mut all);
        !all.is_disjoint(tables)
    }

    /// Whether the step read it. Postgres doesn't count that for a view, but it does for the tables behind it.
    fn was_read(&self, name: &Name, own: bool) -> bool {
        let seen = |name: &Name| self.read.contains(name) || (own && self.written.contains(name));
        if self.catalog.get(name).is_none_or(Thing::has_rows) {
            return seen(name);
        }
        let mut tables = BTreeSet::new();
        behind(self.catalog, name, &mut tables);
        tables.is_empty() || tables.iter().any(seen)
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
                behind(self.catalog, source, &mut placed);
            }
            parents.insert(table.clone(), found);
        }
        // What the program looked at before it wrote something. A table that the step also writes only counts
        // when the code says this, because changing rows is reading them too. And not when all it asks is what's new.
        let look = |(mention, far): &(Mention, bool)| self.known(mention).filter(|name| !(*far && self.shows(name, self.written)));
        let looked: BTreeSet<Name> = said.looks.iter().filter_map(look).collect();
        let looked: Vec<Name> = looked.into_iter().filter(|name| self.was_read(name, false) && !self.shows(name, self.memory)).collect();
        // Someone who looks at a view reads the tables behind it, but it's the view that they use.
        let mut hidden = self.memory.clone();
        for name in &looked {
            behind(self.catalog, name, &mut hidden);
        }
        let outside = self.read.iter().filter(|name| !self.written.contains(*name) && !hidden.contains(*name));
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
    fn finds_a_name_whatever_its_capitals() {
        for text in ["select * from RAW.Orders", "select * from \"orders\"", "ORDERS"] {
            assert!(has_name(text, "orders"), "{text}");
        }
        assert!(
            has_name("select * from \"Orders\"", "Orders") && !has_name("select * from raw.order", "orders") && !has_name("", "orders")
        );
    }

    #[test]
    fn knows_which_words_are_really_in_there() {
        let sql = "select now (), Current_Date, 'random()' as a, b.today /* uuid() */ from b -- today()";
        assert!(["now()", "now", "current_date", "today", "b"].iter().all(|word| uses_word(sql, word)));
        assert!(!["random()", "uuid()", "today()", "current", "current_date()"].iter().any(|word| uses_word(sql, word)));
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
    fn a_table_can_look_like_another_one() {
        for nothing in [
            "create table s.a (like raw.b including all)",
            "create unlogged table if not exists s.a (id int references raw.b, n int)",
            "create table s.a () inherits (raw.b)",
            "create table s.a as select * from raw.b where 1 = 0",
            "create table s.a as (select * from raw.b where 1=2)",
            "create temp table s.a on commit drop as select * from raw.b where false",
            "select * into s.a from raw.b limit 0",
            "create table s.a as table raw.b with no data",
        ] {
            assert_eq!(said(nothing), ["s.a < "], "{nothing}");
        }
        for all in [
            "create table s.a as select * from raw.b where n = 0",
            "create table s.a as select * from raw.b where 1 = 1",
            "create table s.a as select * from raw.b limit 10",
            "create table s.a as select * from raw.b with data",
            "create table s.a partition of raw.b for values in (0)",
        ] {
            assert_eq!(said(all), ["s.a < raw.b"], "{all}");
        }
        // Only the last part of this finds nothing.
        assert_eq!(said("create table s.a as select * from raw.b union all select * from raw.c where 1 = 0"), ["s.a < raw.b raw.c"]);
    }

    #[test]
    fn counting_rows_makes_nothing_of_them() {
        let only = |sql: &str| {
            let mut said = Said::default();
            sql.lines().for_each(|line| said.add(line));
            said.only_counts(&Name::read("s.a"))
        };
        for sql in [
            "insert into m.log select 's.a', count(*), now() from s.a",
            "insert into m.log select 'b', count(*) from s.b group by n union all select 'a', coalesce(max(at), now())::date from s.a",
            "insert into m.log values ('s.a', (select count(*) from s.a where n > 0))",
            "insert into m.log select 's.a', count(*), (select n from s.b limit 1) from s.a",
            "insert into m.log select 's.a', count(*), sum(case when n is null then 1 else 0 end) from s.a",
            "update m.runs set n = (select count(id) from s.a), last = (select max(at) from s.a)",
            "select count(*) from (select * from s.a where n > (select avg(n) from s.a)) x",
            "create view m.v as select (select min(at) from s.a) as first, (select sum(n) from s.b) as total",
            "with x as (select * from s.a), odd as (select * from x where n is null) insert into m.log select 'odd', count(*) from odd",
            "with new as (insert into s.a select * from s.b returning 1) insert into m.log select 's.a', count(*) from new",
            "create table m.b as select * from s.a limit 0\nselect count(*) from s.a\nselect * from {t}",
            // A program that goes through a list of tables.
            "select count(*) from only {t}\ndelete from {t}",
            "select count(*) from \"{s}\".\"{t}\"",
            "insert into m.log select '{t}', count(*) from {t}\n{n} rows from {t}",
            "select count(*) from s.{t}\nselect * from \"b\".\"{t}\"\ninsert into m.log values (%s, %s)",
            "select extract(day from %s), count(*) from \nselect 1 from s.b where n is distinct from %s",
            "do $$ begin execute format('select count(*) from %I.%I', a, b) into n; insert into m.log values (n); end $$",
        ] {
            assert!(only(sql), "{sql}");
        }
        for sql in [
            "insert into m.b select * from s.a",
            "insert into m.b select n, count(*) from s.a group by n",
            "insert into m.b select count(*) from s.b union all select n from s.a",
            "insert into m.b select count(*), sum(n) from s.a",
            "with x as (select * from s.a) insert into m.b select n, (select count(*) from x) from x",
            "with new as (insert into m.b select * from s.a returning 1) insert into m.log select 'm.b', count(*) from new",
            "create table m.top as select * from s.a order by n desc limit 1",
            "insert into m.b select count(*), sum(case when n > 0 then n else 0 end) from s.a",
            "insert into m.b select count(*) over () from s.a",
            "insert into m.b select count(*), (select n from s.a limit 1) from s.b",
            "insert into m.b select n, (select count(*) from s.b) from s.a",
            "insert into m.log select count(*) from s.a; insert into m.b select n from s.a",
            "insert into m.log select count(*) from {t}\ninsert into m.b select * from {t}",
            "select count(*) from {t}\ncopy {t} to stdout",
            "select count(*) from {t}\ncopy (select * from {t}) to stdout",
            "update m.b set n = a.n from s.a a",
            "copy s.a to stdout",
            // Nothing in here says what it does with this one.
            "select count(*) from s.b",
            "select count(*) from b.{t}",
            "call m.log()",
        ] {
            assert!(!only(sql), "{sql}");
        }
    }

    #[test]
    fn knows_where_rows_come_from() {
        let explains = |sql: &str| {
            let mut said = Said::default();
            sql.lines().for_each(|line| said.add(line));
            said.explains(&Name::read("s.a"))
        };
        for sql in [
            "insert into s.a values (%s, %s)",
            "create table if not exists s.a (id int generated always as identity)\ntruncate s.a\ninsert into s.a select 1",
            "create table s.a as select 1",
            "update s.a set n = %s",
            "delete from s.a where n < 3\ninsert into s.a select 1",
        ] {
            assert!(explains(sql), "{sql}");
        }
        for sql in [
            "insert into s.a {query}",
            "create table s.a as {query}\ninsert into s.a select 1",
            "copy s.a from stdin\ninsert into s.a select 1",
            "insert into s.a select * from {t}",
            "truncate s.a",
            "insert into {t} select 1",
        ] {
            assert!(!explains(sql), "{sql}");
        }
    }

    #[test]
    fn knows_what_was_there_before() {
        let old = |sql: &str| Said::of(sql).takes_old(&Name::read("m.b"), &Name::read("s.a"), &Name::read("s.a"));
        for sql in [
            "insert into m.b select * from s.a; truncate s.a; insert into s.a select * from r.a",
            "truncate s.a; insert into m.b select * from s.a; copy s.a from stdin",
            "with gone as (delete from only s.a returning *) insert into m.b select * from gone; insert into s.a select * from r.a",
        ] {
            assert!(old(sql), "{sql}");
        }
        for sql in [
            "insert into s.a select * from r.a; insert into m.b select * from s.a",
            "insert into m.b select * from s.a; insert into s.a select 1; insert into m.b select * from s.a",
            "insert into m.b select * from s.a; truncate s.a",
            "insert into m.b select * from r.a; insert into s.a select 1",
        ] {
            assert!(!old(sql), "{sql}");
        }
    }

    #[test]
    fn knows_whose_rules_are_off() {
        let off = |sql: &str| {
            let mut all = Said::default();
            all.add(sql);
            ["raw.o", "s.a"].map(|name| all.breaks_rules(&Name::read(name)))
        };
        assert_eq!(off("SET LOCAL session_replication_role = replica; copy raw.o from stdin"), [true, true]);
        assert_eq!(off("set session_replication_role to 'replica'"), [true, true]);
        assert_eq!(
            off("SET session_replication_role = DEFAULT; reset session_replication_role; show session_replication_role"),
            [false; 2]
        );
        assert_eq!(off("set local session_replication_role to local; SET session_replication_role = origin"), [false; 2]);
        assert_eq!(off("alter table only s.a disable trigger all; alter table raw.o enable trigger all"), [false, true]);
        assert_eq!(off("do $$ begin alter table if exists o * disable trigger all; end $$"), [true, false]);
        // Nobody can tell which one this is.
        assert_eq!(off("alter table {schema}.{table} disable trigger all"), [true, true]);
        assert_eq!(off("alter table raw.{table} disable trigger all"), [true, true]);
        assert_eq!(off("alter table raw.o disable trigger user"), [false; 2]);
    }

    #[test]
    fn reads_psql_commands_and_functions() {
        assert_eq!(said("\\copy raw.o (id, n) from 'o.csv' csv header\ninsert into s.a select * from raw.o;"), ["raw.o < ", "s.a < raw.o"]);
        assert_eq!(
            said("select max(id) as last from s.b \\gset now_\ninsert into s.a select * from raw.o where id > :now_last"),
            ["s.a < raw.o"]
        );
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
        web(written, read, &[], sql)
    }

    fn web(written: &[&str], read: &[&str], memory: &[&str], sql: &str) -> Vec<String> {
        let mut catalog = Catalog::new();
        for name in ["raw.o", "raw.c", "raw.x", "s.o", "s.c", "s.t", "s.v", "s.m"] {
            catalog.insert(Name::read(name), Thing::default());
        }
        catalog.insert(Name::read("s.v"), Thing { definition: Some("…".into()), reads: names(&["s.o"]), ..Thing::default() });
        let stored = Thing { definition: Some("…".into()), stored: true, reads: names(&["raw.x"]), ..Thing::default() };
        catalog.insert(Name::read("s.m"), stored);
        let (written, read, memory) = (names(written), names(read), names(memory));
        let mut said = Said::default();
        // Every line is a text of its own in the program.
        sql.lines().for_each(|line| said.add(line));
        let found = Seen { written: &written, read: &read, catalog: &catalog, memory: &memory }.parents(&said);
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
        // A program that only wants to know which columns there are makes nothing of the rows.
        let sql = "select * from raw.o limit 0\ninsert into s.o select * from raw.o\ninsert into s.t values (%s)";
        assert_eq!(parents(&["s.o", "s.t"], &["raw.o"], sql), ["s.o < raw.o", "s.t < "]);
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

    /// Many loads only fetch what's new, so they look up what they have.
    #[test]
    fn a_load_makes_nothing_of_what_it_looks_up() {
        let own = ["raw.o", "raw.c"];
        let both = |memory: &[&str], sql| web(&own, &own, memory, sql);
        let sql = "select id from raw.o\ninsert into raw.o values (%s)\nselect id from raw.c\ninsert into raw.c values (%s)";
        assert_eq!(both(&own, sql), ["raw.c < ", "raw.o < "]);
        // The code doesn't always say where the rows go.
        assert_eq!(both(&own, "select id from raw.o\nselect id from raw.c"), ["raw.c < ", "raw.o < "]);
        // Any other step can make something of it.
        assert_eq!(both(&[], sql), ["raw.c < raw.o", "raw.o < raw.c"]);
        // So can a statement, and a table of an earlier step is news for a load as well.
        assert_eq!(both(&own, "insert into raw.c select * from raw.o"), ["raw.c < raw.o", "raw.o < "]);
        let sql = "select id from s.o\ninsert into raw.c values (%s)";
        assert_eq!(web(&["raw.c"], &["s.o"], &["raw.c"], sql), ["raw.c < s.o"]);
        // What a later step fills isn't, whether the code says that it looks there or not, or through a view.
        for sql in [sql, "insert into raw.c values (%s)", "", "select id from s.v"] {
            assert_eq!(web(&["raw.c"], &["s.o"], &["raw.c", "s.o"], sql), ["raw.c < "], "{sql}");
        }
        // That view can also show something that nobody fills later, such as what to fetch.
        assert_eq!(web(&["raw.c"], &["s.o", "raw.x"], &["raw.c", "s.o"], "select id from s.v"), ["raw.c < raw.x"]);
    }

    /// Other steps look for what's new as well. That doesn't make their tables from each other.
    #[test]
    fn asking_how_far_it_got_makes_nothing_of_it() {
        let step = |ask: &str| {
            let sql = format!("{ask}\ninsert into s.o select * from raw.o where id > %s\ninsert into s.c values (%s)");
            parents(&["s.o", "s.c"], &["raw.o", "raw.c", "s.o"], &sql)
        };
        for ask in [
            "select coalesce(max(id), 0) from s.o",
            "select min(day), max(day) + 1 as next from s.o where shop = %s",
            "select id, day from s.o order by day desc limit 1",
        ] {
            assert_eq!(step(ask), ["s.c < raw.c", "s.o < raw.o"], "{ask}");
        }
        for all in [
            "select id from s.o",
            "select shop, max(id) from s.o group by shop",
            "select id, max(id) over () from s.o",
            "select id from s.o limit 1",
        ] {
            assert_eq!(step(all), ["s.c < raw.c s.o", "s.o < raw.o"], "{all}");
        }
        // Once the rows are in there, it's for something else.
        let sql = "insert into s.o select * from raw.o\nselect max(id) from s.o\ninsert into s.t values (%s)";
        assert_eq!(parents(&["s.o", "s.t"], &["raw.o", "s.o"], sql), ["s.o < raw.o", "s.t < s.o"]);
        // So it is in a table of another step.
        assert_eq!(parents(&["s.t"], &["s.o"], "select max(id) from s.o\ninsert into s.t values (%s)"), ["s.t < s.o"]);
    }
}
