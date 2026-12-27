//! What a Postgres database is made of, written down so completely that it can be made again somewhere else.
//!
//! This knows nothing about pipelines or releases. What it can't write down, it names, so nobody has to guess.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, Write},
};

use anyhow::{Context, Result};
use postgres::{Client, GenericClient};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    jinja::{quote_ident, quote_text},
    postgres::{Name, refused},
    warehouse::Column,
};

/// Everything that decides how Postgres writes something down. Without a place to look for names, it writes every name
/// with its schema. And two servers write a value in the same way, whatever their own settings are.
pub const PLAIN: &str = "SET LOCAL search_path = ''; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, YMD';
    SET LOCAL intervalstyle = 'postgres'; SET LOCAL extra_float_digits = 1; SET LOCAL bytea_output = 'hex'; SET LOCAL lc_monetary = 'C';
    SET LOCAL statement_timeout = 0; SET LOCAL idle_in_transaction_session_timeout = 0; SET LOCAL synchronize_seqscans = off;
    SET LOCAL row_security = off; SET LOCAL check_function_bodies = off;
    SELECT set_config('transaction_timeout', '0', true) WHERE current_setting('transaction_timeout', true) IS NOT NULL";

/// The description of every schema that Gremlin has in someone's database starts with this.
pub const KEPT_BY: &str = "Kept by Pipe Gremlin";

/// A column, with everything that decides what can be in it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    /// The type with its limits: character varying(20).
    pub kind: String,
    #[serde(default)]
    collation: Option<String>,
    required: bool,
    #[serde(default)]
    default: Option<String>,
    /// Postgres works out what's in it: s when it also keeps that, v when it doesn't.
    generated: String,
    /// Every new row gets the next number: a if nobody can choose another one, d if they can.
    identity: String,
    #[serde(default)]
    storage: Option<String>,
    #[serde(default)]
    compression: Option<String>,
    /// The default is the next number of a sequence that belongs to this column.
    #[serde(default)]
    counts: bool,
    #[serde(default)]
    pub counter: Option<Counter>,
    #[serde(default)]
    comment: Option<String>,
}

/// A sequence: what gives out numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counter {
    pub name: Name,
    kind: String,
    start: i64,
    step: i64,
    low: i64,
    high: i64,
    cache: i64,
    cycle: bool,
    /// The last number that it gave out, or the first that it will.
    #[serde(default)]
    pub last: i64,
    #[serde(default)]
    pub called: bool,
    /// Whether this login may not even see where it is.
    #[serde(default, skip_serializing)]
    pub hidden: bool,
}

impl Counter {
    fn options(&self) -> String {
        let Self { step, low, high, start, cache, .. } = self;
        let cycle = if self.cycle { "CYCLE" } else { "NO CYCLE" };
        format!("INCREMENT BY {step} MINVALUE {low} MAXVALUE {high} START WITH {start} CACHE {cache} {cycle}")
    }

    fn create(&self, at: &Name) -> String {
        format!("CREATE SEQUENCE {} AS {} {}", at.sql(), self.kind, self.options())
    }

    /// Puts a new one exactly where this one is.
    fn put(&self, at: &Name) -> String {
        format!("SELECT setval({}::regclass, {}, {})", quote_text(&at.sql()), self.last, self.called)
    }

    /// Lets one that was there already go on where this one is. Unlike setval alone, Postgres takes this back together with
    /// everything else.
    fn go_on(&self, at: &Name) -> String {
        let start = |number: i64| format!("ALTER SEQUENCE {} RESTART WITH {number}", at.sql());
        self.next().map_or_else(|| format!("{}; {}", start(self.last), self.put(at)), start)
    }

    /// Whether it's made in the same way, wherever it is now.
    pub fn is_like(&self, other: &Self) -> bool {
        self.options() == other.options() && self.kind == other.kind
    }

    /// Whether it's still where it was, by the name that it has now.
    pub fn stands(&self, t: &mut impl GenericClient, at: &Name) -> Result<bool> {
        if self.hidden {
            return Ok(true);
        }
        let row = t.query_one(&format!("SELECT last_value, is_called FROM {}", at.sql()), &[]).map_err(refused)?;
        Ok((self.last, self.called) == (row.get(0), row.get(1)))
    }

    /// The number that it gives out next, unless there are none left.
    fn next(&self) -> Option<i64> {
        let next = self.last.checked_add(self.step).filter(|next| (self.low..=self.high).contains(next));
        match next {
            _ if !self.called => Some(self.last),
            None if self.cycle => Some(if self.step > 0 { self.low } else { self.high }),
            next => next,
        }
    }
}

/// A sequence that has to go on somewhere else than where it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    pub name: Name,
    pub from: Counter,
    to: Counter,
}

impl Count {
    /// Nothing if both give out the same number next.
    pub fn new(from: &Counter, to: &Counter) -> Option<Self> {
        (from.next() != to.next()).then(|| Self { name: from.name.clone(), from: from.clone(), to: to.clone() })
    }

    pub fn back(&self) -> Self {
        Self { name: self.name.clone(), from: self.to.clone(), to: self.from.clone() }
    }

    /// Lets it go on there, unless something else took a number from it meanwhile. Returns whether it did.
    pub fn go(&self, t: &mut impl GenericClient) -> Result<bool> {
        let step = "SELECT seqincrement FROM pg_sequence WHERE seqrelid = $1::text::regclass";
        let step: i64 = t.query_one(step, &[&self.name.sql()]).map_err(refused)?.get(0);
        // It stays the same, but from here on nobody else gets a number.
        t.batch_execute(&format!("ALTER SEQUENCE {} INCREMENT BY {step}", self.name.sql())).map_err(refused)?;
        let row = t.query_one(&format!("SELECT last_value, is_called FROM {}", self.name.sql()), &[]).map_err(refused)?;
        let now = Counter { last: row.get(0), called: row.get(1), ..self.from.clone() };
        let same = step == self.from.step && now.next() == self.from.next();
        if same {
            t.batch_execute(&self.to.go_on(&self.name)).map_err(refused)?;
        }
        Ok(same)
    }
}

/// A rule for what can be in a table: a key, or a check of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    definition: String,
}

/// A rule that every row has to have a partner in another table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub name: String,
    pub to: Name,
    /// What comes before and after the name of that table.
    head: String,
    tail: String,
    #[serde(default)]
    comment: Option<String>,
}

impl Link {
    /// The columns that it leads to, the way they're written in SQL.
    pub fn columns(&self) -> Vec<String> {
        let mut quoted = false;
        // Between quotes, anything can belong to a name.
        let mut is_sign = |letter: char| {
            quoted ^= letter == '"';
            !quoted
        };
        let inside: String = self.tail.chars().skip(1).take_while(|letter| !(is_sign(*letter) && *letter == ')')).collect();
        inside.split(|letter| is_sign(letter) && letter == ',').map(|name| name.trim_start().to_string()).collect()
    }

    pub fn add(&self, from: &Name, to: &Name) -> String {
        let (name, from) = (quote_ident(&self.name), from.sql());
        let comment = self.comment.is_some().then(|| format!("; {}", say(&format!("CONSTRAINT {name} ON {from}"), &self.comment)));
        format!(
            "ALTER TABLE {from} ADD CONSTRAINT {name} {} REFERENCES {}{}{}",
            self.head,
            to.sql(),
            self.tail,
            comment.unwrap_or_default()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub name: String,
    unique: bool,
    /// What comes after the name of the table.
    rest: String,
}

impl Index {
    fn create(&self, at: &Name) -> String {
        let unique = if self.unique { "UNIQUE " } else { "" };
        format!("CREATE {unique}INDEX {} ON {} {}", quote_ident(&self.name), at.sql(), self.rest)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trigger {
    pub name: String,
    definition: String,
    enabled: String,
}

impl Trigger {
    /// With the names in it as they were, so only once everything is in its place.
    fn create(&self, on: &Name) -> Vec<String> {
        let state = (self.enabled != "O").then(|| self.enable(on));
        [self.definition.clone()].into_iter().chain(state).collect()
    }

    /// Lets it do its work again, for as far as it did that before.
    pub fn enable(&self, on: &Name) -> String {
        let how = match self.enabled.as_str() {
            "D" => "DISABLE",
            "R" => "ENABLE REPLICA",
            "A" => "ENABLE ALWAYS",
            _ => "ENABLE",
        };
        format!("ALTER TABLE {} {how} TRIGGER {}", on.sql(), quote_ident(&self.name))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statistic {
    pub name: Name,
    pub definition: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    #[serde(default)]
    pub fields: Vec<Field>,
    unlogged: bool,
    options: Vec<String>,
    /// How Postgres stores it, if that's not in its usual way.
    #[serde(default)]
    method: Option<String>,
    /// What other databases that follow this one get to know about a row that goes.
    #[serde(default)]
    replica: Option<String>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub links: Vec<Link>,
    #[serde(default)]
    pub indexes: Vec<Index>,
    #[serde(default)]
    pub triggers: Vec<Trigger>,
    /// What Postgres keeps count of, for columns that belong together.
    #[serde(default)]
    pub statistics: Vec<Statistic>,
    #[serde(default)]
    comment: Option<String>,
}

fn list(names: impl IntoIterator<Item = String>) -> String {
    names.into_iter().collect::<Vec<_>>().join(", ")
}

/// Options that a table or a view was made with: fillfactor=70.
fn with(options: &[String]) -> String {
    let one = |option: &String| match option.split_once('=') {
        Some((key, value)) => format!("{key} = {}", quote_text(value)),
        None => option.clone(),
    };
    if options.is_empty() { String::new() } else { format!(" WITH ({})", list(options.iter().map(one))) }
}

fn say(what: &str, comment: &Option<String>) -> String {
    format!("COMMENT ON {what} IS {}", comment.as_deref().map_or("NULL".into(), quote_text))
}

impl Table {
    pub fn columns(&self) -> Vec<Column> {
        self.fields.iter().map(|field| Column { name: field.name.clone(), kind: field.kind.clone() }).collect()
    }

    /// The columns that take a value, as they go in a query. Postgres works out the other ones itself.
    /// `of` comes before each of them, for a query that has other columns as well.
    pub fn filled(&self, of: &str) -> String {
        list(self.fields.iter().filter(|field| field.generated.is_empty()).map(|field| format!("{of}{}", quote_ident(&field.name))))
    }

    /// All columns, as they go in a query.
    pub fn every(&self) -> String {
        list(self.fields.iter().map(|field| quote_ident(&field.name)))
    }

    pub fn counters(&self) -> impl Iterator<Item = &Counter> {
        self.fields.iter().filter_map(|field| field.counter.as_ref())
    }

    /// Makes the table without anything in it. It can be somewhere else than where it belongs, and then what's part of it
    /// goes along.
    pub fn create(&self, at: &Name) -> Vec<String> {
        let near = |counter: &Counter| Name::new(&at.schema, &counter.name.name);
        let mut all: Vec<String> =
            self.fields.iter().filter(|f| f.counts).filter_map(|f| f.counter.as_ref()).map(|c| c.create(&near(c))).collect();
        let field = |field: &Field| {
            let Field { kind, .. } = field;
            let mut text = format!("{} {kind}", quote_ident(&field.name));
            if let Some(collation) = &field.collation {
                text += &format!(" COLLATE {collation}");
            }
            match (field.generated.as_str(), field.identity.as_str(), &field.counter) {
                ("", "", counter) => {
                    let own = counter.as_ref().filter(|_| field.counts);
                    let own = own.map(|counter| format!("nextval({}::regclass)", quote_text(&near(counter).sql())));
                    text += &own.or(field.default.clone()).map(|value| format!(" DEFAULT {value}")).unwrap_or_default();
                }
                ("", identity, counter) => {
                    let how = if identity == "a" { "ALWAYS" } else { "BY DEFAULT" };
                    let options = counter.as_ref().map(|c| format!(" (SEQUENCE NAME {} {})", near(c).sql(), c.options()));
                    text += &format!(" GENERATED {how} AS IDENTITY{}", options.unwrap_or_default());
                }
                (kept, ..) => {
                    let how = if kept == "v" { "VIRTUAL" } else { "STORED" };
                    text += &format!(" GENERATED ALWAYS AS ({}) {how}", field.default.as_deref().unwrap_or_default());
                }
            }
            if field.required { text + " NOT NULL" } else { text }
        };
        let unlogged = if self.unlogged { "UNLOGGED " } else { "" };
        let method = self.method.as_ref().map(|method| format!(" USING {}", quote_ident(method))).unwrap_or_default();
        let (table, fields) = (at.sql(), list(self.fields.iter().map(field)));
        all.push(format!("CREATE {unlogged}TABLE {table} ({fields}){method}{}", with(&self.options)));
        for field in &self.fields {
            let column = format!("{table}.{}", quote_ident(&field.name));
            if let Some(counter) = field.counter.as_ref().filter(|_| field.counts) {
                all.push(format!("ALTER SEQUENCE {} OWNED BY {column}", near(counter).sql()));
            }
            for (what, value) in [("STORAGE", &field.storage), ("COMPRESSION", &field.compression)] {
                all.extend(
                    value.as_ref().map(|value| format!("ALTER TABLE {table} ALTER {} SET {what} {value}", quote_ident(&field.name))),
                );
            }
        }
        all.extend(self.comments(at, &Self::default()));
        all
    }

    /// What Postgres does faster once the rows are in: keys and indexes. The numbers go on where they are.
    pub fn finish(&self, at: &Name) -> Vec<String> {
        let table = at.sql();
        let rules =
            self.rules.iter().map(|rule| format!("ALTER TABLE {table} ADD CONSTRAINT {} {}", quote_ident(&rule.name), rule.definition));
        let counters = self.counters().map(|counter| counter.put(&Name::new(&at.schema, &counter.name.name)));
        let replica = self.replica.iter().map(|how| format!("ALTER TABLE {table} REPLICA IDENTITY {how}"));
        rules.chain(self.indexes.iter().map(|index| index.create(at))).chain(counters).chain(replica).collect()
    }

    /// What has the name of the table in it, so it can only be made where the table belongs.
    pub fn extras(&self, at: &Name) -> Vec<String> {
        self.triggers.iter().flat_map(|trigger| trigger.create(at)).chain(self.counted()).collect()
    }

    fn counted(&self) -> impl Iterator<Item = String> {
        self.statistics.iter().map(|statistic| statistic.definition.clone())
    }

    /// What it takes to get from the descriptions of another version to these.
    pub fn comments(&self, at: &Name, last: &Self) -> Vec<String> {
        let old = |name: &str| last.fields.iter().find(|field| field.name == name).and_then(|field| field.comment.clone());
        let fields = self.fields.iter().filter(|field| field.comment != old(&field.name));
        let fields = fields.map(|field| say(&format!("COLUMN {}.{}", at.sql(), quote_ident(&field.name)), &field.comment));
        let own = (self.comment != last.comment).then(|| say(&format!("TABLE {}", at.sql()), &self.comment));
        own.into_iter().chain(fields).collect()
    }

    /// The numbers that go on somewhere else than in another version, and how to get back from there. They have the names
    /// from that one.
    pub fn moved_on(&self, last: &Self) -> Vec<Count> {
        let pairs = self.fields.iter().filter_map(|field| {
            let old = last.fields.iter().find(|old| old.name == field.name)?.counter.as_ref()?;
            Some((field.counter.as_ref()?, old))
        });
        pairs.filter_map(|(new, old)| Count::new(old, new)).collect()
    }

    /// Where the numbers of an older version have to go on, when someone got some from this one after it was `then`.
    pub fn given_out(&self, then: &Self, old: &Self) -> Vec<Count> {
        let counter =
            |table: &Self, name: &str| table.fields.iter().find(|field| field.name == name).and_then(|field| field.counter.clone());
        let moved = self.fields.iter().filter_map(|field| {
            let (here, then) = (field.counter.as_ref()?, counter(then, &field.name)?);
            Count::new(&then, here)?;
            Count::new(&counter(old, &field.name)?, here)
        });
        moved.collect()
    }

    /// The links that this has and another version doesn't, whatever they're called.
    pub fn links_beyond<'a>(&'a self, other: &'a Self) -> impl Iterator<Item = &'a Link> {
        let same = |a: &Link, b: &Link| (&a.head, &a.to, &a.tail) == (&b.head, &b.to, &b.tail);
        self.links.iter().filter(move |link| !other.links.iter().any(|o| same(o, link)))
    }

    /// The table by itself, without what ties it to something else or does something by itself.
    pub fn alone(&self) -> Self {
        Self { links: Vec::new(), triggers: Vec::new(), statistics: Vec::new(), ..self.clone() }
    }

    /// Whether this is made in the same way. The names of keys and indexes don't count: a step that makes its table again
    /// every day can get another one every time. What it says about itself and where its numbers are is another matter too.
    pub fn is_like(&self, other: &Self) -> bool {
        self.bare() == other.bare()
    }

    fn bare(&self) -> Self {
        let mut bare = self.clone();
        bare.comment = None;
        for field in &mut bare.fields {
            field.comment = None;
            if field.counts {
                field.default = None;
            }
            if let Some(counter) = &mut field.counter {
                (counter.name, counter.last, counter.called, counter.hidden) = (Name::new("", ""), 0, false, false);
            }
        }
        bare.rules.iter_mut().for_each(|rule| rule.name.clear());
        bare.links.iter_mut().for_each(|link| (link.name, link.comment) = (String::new(), None));
        bare.indexes.iter_mut().for_each(|index| index.name.clear());
        bare.rules.sort_by(|a, b| a.definition.cmp(&b.definition));
        bare.links.sort_by(|a, b| (&a.head, &a.to).cmp(&(&b.head, &b.to)));
        bare.indexes.sort_by(|a, b| a.rest.cmp(&b.rest));
        bare
    }

    /// In words, what this has that another version doesn't.
    pub fn beyond(&self, other: &Self) -> Vec<String> {
        let mut all = Vec::new();
        let rule = |rule: &&Rule| !other.rules.iter().any(|o| o.definition == rule.definition);
        all.extend(self.rules.iter().filter(rule).map(|rule| {
            if rule.definition.starts_with("PRIMARY KEY") { "its primary key".into() } else { format!("the rule {}", rule.name) }
        }));
        all.extend(self.links_beyond(other).map(|link| format!("the link to {}", link.to)));
        let index = |index: &&Index| !other.indexes.iter().any(|o| (&o.rest, o.unique) == (&index.rest, index.unique));
        all.extend(self.indexes.iter().filter(index).map(|index| format!("the index {}", index.name)));
        let trigger = |trigger: &&Trigger| !other.triggers.contains(trigger);
        all.extend(self.triggers.iter().filter(trigger).map(|trigger| format!("the trigger {}", trigger.name)));
        all.extend(said_beyond(&self.comment, self.fields.iter(), &other.comment, &other.fields));
        for field in &self.fields {
            let Some(old) = other.fields.iter().find(|old| old.name == field.name) else { continue };
            let name = &field.name;
            if field.required && !old.required {
                all.push(format!("the rule that {name} is never empty"));
            }
            let fills = |field: &Field| field.default.is_some() || !field.identity.is_empty();
            if fills(field) && (!fills(old) || (field.default != old.default && !field.counts)) {
                all.push(format!("the value that {name} gets by itself"));
            }
        }
        all
    }
}

fn said_beyond<'a>(comment: &Option<String>, fields: impl Iterator<Item = &'a Field>, old: &Option<String>, olds: &[Field]) -> Vec<String> {
    let own = (comment.is_some() && comment != old).then(|| "its description".to_string());
    let new = |field: &&Field| {
        field.comment.is_some() && olds.iter().find(|old| old.name == field.name).is_some_and(|old| old.comment != field.comment)
    };
    own.into_iter().chain(fields.filter(new).map(|field| format!("the description of {}", field.name))).collect()
}

/// A view. A stored one also has rows of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    pub definition: String,
    options: Vec<String>,
    /// Whether it keeps rows of its own.
    pub stored: bool,
    /// Whether it doesn't have those yet. Then nobody can read it.
    #[serde(default)]
    pub empty: bool,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default)]
    pub indexes: Vec<Index>,
    #[serde(default)]
    pub triggers: Vec<Trigger>,
    #[serde(default)]
    comment: Option<String>,
}

impl View {
    pub fn columns(&self) -> Vec<Column> {
        self.fields.iter().map(|field| Column { name: field.name.clone(), kind: field.kind.clone() }).collect()
    }

    pub fn keeps_rows(&self) -> bool {
        self.stored && !self.empty
    }

    /// A plain table with the same columns, for whoever only reads it.
    pub fn flat(&self) -> Table {
        let field = |field: &Field| Field {
            name: field.name.clone(),
            kind: field.kind.clone(),
            collation: field.collation.clone(),
            ..Field::default()
        };
        Table { fields: self.fields.iter().map(field).collect(), ..Table::default() }
    }

    fn query(&self) -> &str {
        self.definition.trim_end().trim_end_matches(';')
    }

    /// Lets the view that's there show this from now on. Whatever is made from it doesn't notice. That only works when it keeps
    /// the columns that it has.
    pub fn renew(&self, at: &Name) -> String {
        format!("CREATE OR REPLACE VIEW {}{} AS {}", at.sql(), with(&self.options), self.query())
    }

    /// Whether whatever is made from the other one can go on with this.
    pub fn fits(&self, other: &Self) -> bool {
        let shape = |view: &Self| -> Vec<_> {
            view.fields.iter().map(|f| (f.name.clone(), f.kind.clone(), f.collation.clone(), f.default.clone())).collect()
        };
        // Only making it again gives a new column one of those.
        let plain = self.fields.iter().skip(other.fields.len()).all(|field| field.default.is_none());
        !self.stored && !other.stored && plain && self.triggers == other.triggers && shape(self).starts_with(&shape(other))
    }

    pub fn create(&self, at: &Name) -> Vec<String> {
        let what = if self.stored { "MATERIALIZED VIEW" } else { "VIEW" };
        let none = if self.empty { " WITH NO DATA" } else { "" };
        let mut all = vec![format!("CREATE {what} {}{} AS {}{none}", at.sql(), with(&self.options), self.query())];
        all.extend(self.indexes.iter().map(|index| index.create(at)));
        // Only a view can have one of these: the value that a column gets when someone adds a row by way of the view.
        for field in self.fields.iter().filter(|_| !self.stored) {
            let value = field
                .default
                .as_ref()
                .map(|value| format!("ALTER VIEW {} ALTER {} SET DEFAULT {value}", at.sql(), quote_ident(&field.name)));
            all.extend(value);
        }
        all.extend(self.comments(at, &Self::default()));
        all.extend(self.triggers.iter().flat_map(|trigger| trigger.create(at)));
        all
    }

    pub fn comments(&self, at: &Name, last: &Self) -> Vec<String> {
        let what = if self.stored { "MATERIALIZED VIEW" } else { "VIEW" };
        let old = |name: &str| last.fields.iter().find(|field| field.name == name).and_then(|field| field.comment.clone());
        let fields = self.fields.iter().filter(|field| field.comment != old(&field.name));
        let fields = fields.map(|field| say(&format!("COLUMN {}.{}", at.sql(), quote_ident(&field.name)), &field.comment));
        let own = (self.comment != last.comment).then(|| say(&format!("{what} {}", at.sql()), &self.comment));
        own.into_iter().chain(fields).collect()
    }

    /// Whether it shows the same, whatever it says about itself.
    pub fn is_like(&self, other: &Self) -> bool {
        let bare = |view: &Self| {
            let mut bare = view.clone();
            bare.comment = None;
            bare.fields.iter_mut().for_each(|field| field.comment = None);
            bare
        };
        bare(self) == bare(other)
    }

    /// In words, what this has that another version doesn't.
    pub fn beyond(&self, other: &Self) -> Vec<String> {
        said_beyond(&self.comment, self.fields.iter(), &other.comment, &other.fields)
    }
}

/// A function or a procedure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routine {
    pub definition: String,
    /// f for a function, p for a procedure and w for a function that looks at the rows around it.
    kind: String,
    /// Its name and what it takes, as Postgres wants it when someone talks about it.
    pub call: String,
    #[serde(default)]
    comment: Option<String>,
}

impl Routine {
    fn what(&self) -> &'static str {
        if self.kind == "p" { "PROCEDURE" } else { "FUNCTION" }
    }

    pub fn create(&self) -> Vec<String> {
        // Also when there's nothing to say, because the one that this replaces can have said something.
        vec![self.definition.clone(), say(&format!("{} {}", self.what(), self.call), &self.comment)]
    }

    pub fn drop(&self) -> String {
        format!("DROP {} IF EXISTS {}", self.what(), self.call)
    }
}

/// Something that someone may do with a table, a view, a sequence or a schema.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Right {
    /// Nothing for everyone.
    #[serde(default)]
    pub who: Option<String>,
    pub what: String,
    /// Only for this column.
    #[serde(default)]
    pub column: Option<String>,
    pub more: bool,
}

impl Right {
    fn words(&self) -> (String, String) {
        let column = self.column.as_ref().map(|column| format!(" ({})", quote_ident(column))).unwrap_or_default();
        (format!("{}{column}", self.what), self.who.as_deref().map_or("PUBLIC".into(), quote_ident))
    }

    /// `on` is what it's about, the way that Postgres wants to hear it: "SCHEMA silver", for example.
    pub fn grant(&self, on: &str) -> String {
        let (what, who) = self.words();
        format!("GRANT {what} ON {on} TO {who}{}", if self.more { " WITH GRANT OPTION" } else { "" })
    }

    pub fn revoke(&self, on: &str) -> String {
        let (what, who) = self.words();
        format!("REVOKE {what} ON {on} FROM {who}")
    }
}

/// Whose something is, and who else may do what with it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hands {
    pub owner: String,
    /// Whether anyone ever said something about that. Otherwise it's only for its owner, and everyone can call a function.
    pub said: bool,
    #[serde(default)]
    pub rights: BTreeSet<Right>,
}

impl Hands {
    /// Makes this true for something new: a TABLE, which can be a view as well, or a ROUTINE.
    pub fn restore(&self, kind: &str, name: &str, now: &Self) -> Vec<String> {
        let owner = (self.owner != now.owner).then(|| format!("ALTER {kind} {name} OWNER TO {}", quote_ident(&self.owner)));
        owner.into_iter().chain(self.share(&format!("{kind} {name}"), now)).collect()
    }

    /// What everyone but its owner may do.
    pub fn others(&self) -> impl Iterator<Item = &Right> {
        self.rights.iter().filter(|right| right.who.as_ref() != Some(&self.owner))
    }

    /// Only who else may do what with it. Postgres may have handed out rights to something new already.
    pub fn share(&self, on: &str, now: &Self) -> Vec<String> {
        let mut all = Vec::new();
        // Without any rights, it matters whether someone took those away or never said anything.
        let bare = self.rights.is_empty() && self.said != now.said;
        if (self.said || now.said) && (bare || (&self.owner, &self.rights) != (&now.owner, &now.rights)) {
            let whom: BTreeSet<String> = now.rights.iter().map(|right| right.who.as_deref().map_or("PUBLIC".into(), quote_ident)).collect();
            // Also what they passed on to others. Everyone who should have it gets it back.
            all.extend(whom.iter().map(|who| format!("REVOKE ALL ON {on} FROM {who} CASCADE")));
            let own = self.rights.iter().filter(|right| right.who.as_ref() == Some(&self.owner)).map(|right| right.grant(on));
            let rest = self.others().map(|right| right.grant(on));
            if !self.rights.is_empty() || self.said {
                all.push(format!("REVOKE ALL ON {on} FROM {}", quote_ident(&self.owner)));
                all.extend(own.chain(rest));
            } else {
                all.push(format!("GRANT ALL ON {on} TO {}", quote_ident(&self.owner)));
            }
        }
        all
    }
}

/// Everything in a database that someone made there.
#[derive(Clone, Debug, Default)]
pub struct Blueprint {
    /// What was added to Postgres itself, and the schema where it is.
    pub extensions: BTreeMap<String, String>,
    pub schemas: BTreeMap<String, Option<String>>,
    /// What comes after the name of a type.
    pub types: BTreeMap<Name, String>,
    /// By name and what they take.
    pub routines: BTreeMap<String, Routine>,
    /// The ones that do something else than count the rows of a table.
    pub counters: BTreeMap<Name, Counter>,
    /// The column that one of those goes away with, if there is one.
    pub owned: BTreeMap<Name, (Name, String)>,
    pub tables: BTreeMap<Name, Table>,
    pub views: BTreeMap<Name, View>,
    /// Of every table, view and sequence.
    pub hands: BTreeMap<Name, Hands>,
    /// The same for schemas.
    pub doors: BTreeMap<String, Hands>,
    /// And for functions.
    pub callers: BTreeMap<String, Hands>,
    /// How Postgres itself calls everything: tables and views by their name, and other things with what they are in front of it.
    /// It's another number when something was made again.
    pub marks: BTreeMap<String, u32>,
    /// Whether someone said who may do what with things that aren't there yet.
    pub promises: bool,
    /// What can't be made again the way it is, and why. Someone who only reads such a table finds the same rows in a plain one.
    pub odd: BTreeMap<Name, String>,
    /// How Postgres itself calls every table and view.
    pub numbers: BTreeMap<Name, u32>,
}

/// Something that someone can have rights to.
pub struct Guarded<'a> {
    /// How people call it.
    pub about: String,
    /// How Postgres calls it. That's another one when it was made again.
    pub number: Option<u32>,
    pub hands: &'a Hands,
}

/// Something that belongs to the table with this number.
#[derive(Deserialize)]
struct Of<T> {
    of: u32,
    #[serde(flatten)]
    it: T,
}

/// The answer to a question, with a field for every column.
pub fn ask<T: DeserializeOwned>(client: &mut impl GenericClient, sql: &str) -> Result<Vec<T>> {
    let sql = format!("SELECT coalesce(json_agg(found), '[]')::text FROM ({sql}) AS found");
    let text: String = client.query_one(&sql, &[]).map_err(refused)?.get(0);
    serde_json::from_str(&text).context("Postgres says something about this database that Gremlin can't read")
}

/// What people call a function p in a schema n, with what it takes.
const CALL: &str = "format('%I.%I(%s)', n.nspname, p.proname, pg_get_function_identity_arguments(p.oid))";

/// Which schemas count, if they're called n.
fn ours() -> String {
    format!(
        "n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
         AND coalesce(obj_description(n.oid, 'pg_namespace'), '') NOT LIKE '{KEPT_BY}%'"
    )
}

/// Leaves out what an extension brought along.
fn free(catalog: &str, oid: &str) -> String {
    format!("NOT EXISTS (SELECT FROM pg_depend e WHERE e.classid = '{catalog}'::regclass AND e.objid = {oid} AND e.deptype = 'e')")
}

#[derive(Deserialize)]
struct Relation {
    number: u32,
    name: Name,
    kind: String,
    partition: bool,
    guarded: bool,
    typed: bool,
    family: bool,
    ruled: bool,
    populated: bool,
    #[serde(default)]
    definition: Option<String>,
    options: Vec<String>,
    unlogged: bool,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    replica: Option<String>,
    #[serde(default)]
    comment: Option<String>,
    owner: String,
    said: bool,
}

impl Relation {
    /// Why Gremlin can't make it again.
    fn trouble(&self) -> Option<&'static str> {
        Some(match self.kind.as_str() {
            "p" => "it's cut into partitions",
            "f" => "its rows are in another system",
            _ if self.partition => "it's a part of a table that's cut into partitions",
            _ if self.family => "it inherits from another table, or another one inherits from it",
            _ if self.typed => "it's made from a type",
            _ if self.guarded => "it has rules for who sees which rows",
            _ if self.ruled => "it has a rule (CREATE RULE)",
            _ => return None,
        })
    }
}

impl Blueprint {
    /// Reads everything but the rows, in a transaction that has the settings of PLAIN.
    pub fn read(t: &mut impl GenericClient) -> Result<Self> {
        let (ours, free_table, free_type, free_call) =
            (ours(), free("pg_class", "c.oid"), free("pg_type", "y.oid"), free("pg_proc", "p.oid"));
        let mut all = Self::default();

        #[derive(Deserialize)]
        struct Pair {
            name: String,
            #[serde(default)]
            about: Option<String>,
        }
        let extensions = "SELECT e.extname AS name, n.nspname AS about FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace
                          WHERE e.extname <> 'plpgsql'";
        all.extensions = ask::<Pair>(t, extensions)?.into_iter().map(|p| (p.name, p.about.unwrap_or_default())).collect();
        let free_schema = free("pg_namespace", "n.oid");
        let schemas = format!(
            "SELECT n.nspname AS name, obj_description(n.oid, 'pg_namespace') AS about FROM pg_namespace n WHERE {ours} AND {free_schema}"
        );
        all.schemas = ask::<Pair>(t, &schemas)?.into_iter().map(|p| (p.name, p.about)).collect();

        self::types(t, &mut all, &ours, &free_type)?;
        let calls = format!(
            "SELECT {CALL} AS call, p.prokind AS kind,
                    CASE WHEN p.prokind <> 'a' THEN pg_get_functiondef(p.oid) END AS definition, obj_description(p.oid, 'pg_proc') AS comment,
                    n.nspname AS schema, p.proname AS name
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE {ours} AND {free_call}"
        );
        #[derive(Deserialize)]
        struct Call {
            schema: String,
            name: String,
            call: String,
            kind: String,
            #[serde(default)]
            definition: Option<String>,
            #[serde(default)]
            comment: Option<String>,
        }
        for Call { schema, name, call, kind, definition, comment } in ask(t, &calls)? {
            match definition {
                Some(definition) => drop(all.routines.insert(call.clone(), Routine { definition, kind, call, comment })),
                None => drop(all.odd.insert(Name::new(&schema, &name), "it's an aggregate of someone's own".into())),
            }
        }

        let relations = format!(
            "SELECT c.oid::int8 AS number, json_build_object('schema', n.nspname, 'name', c.relname) AS name, c.relkind AS kind,
                    c.relispartition AS partition, c.relrowsecurity OR EXISTS (SELECT FROM pg_policy p WHERE p.polrelid = c.oid) AS guarded,
                    c.reloftype <> 0 AS typed,
                    c.relkind <> 'p' AND EXISTS (SELECT FROM pg_inherits i WHERE c.oid IN (i.inhrelid, i.inhparent)) AS family,
                    EXISTS (SELECT FROM pg_rewrite w WHERE w.ev_class = c.oid AND w.rulename <> '_RETURN') AS ruled,
                    c.relispopulated AS populated,
                    CASE WHEN c.relkind IN ('v', 'm') THEN pg_get_viewdef(c.oid) END AS definition,
                    coalesce(c.reloptions, '{{}}') AS options, c.relpersistence = 'u' AS unlogged, nullif(am.amname, 'heap') AS method,
                    CASE c.relreplident WHEN 'f' THEN 'FULL' WHEN 'n' THEN 'NOTHING' WHEN 'i' THEN
                        (SELECT 'USING INDEX ' || quote_ident(ic.relname) FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid
                         WHERE i.indrelid = c.oid AND i.indisreplident) END AS replica,
                    obj_description(c.oid, 'pg_class') AS comment, pg_get_userbyid(c.relowner) AS owner,
                    c.relacl IS NOT NULL OR EXISTS (SELECT FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attacl IS NOT NULL) AS said
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_am am ON am.oid = c.relam AND c.relkind IN ('r', 'm')
             WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND {ours} AND {free_table}"
        );
        let mut names: BTreeMap<u32, Name> = BTreeMap::new();
        for relation in ask::<Relation>(t, &relations)? {
            let name = relation.name.clone();
            names.insert(relation.number, name.clone());
            all.numbers.insert(name.clone(), relation.number);
            let trouble = relation.trouble();
            let Relation { kind, definition, options, unlogged, method, replica, comment, owner, said, populated, .. } = relation;
            all.hands.insert(name.clone(), Hands { owner, said, rights: BTreeSet::new() });
            all.odd.extend(trouble.map(|why| (name.clone(), why.to_string())));
            match definition {
                Some(definition) => {
                    let view = View { definition, options, stored: kind == "m", empty: !populated, comment, ..View::default() };
                    all.views.insert(name, view);
                }
                None => drop(all.tables.insert(name, Table { unlogged, options, method, replica, comment, ..Table::default() })),
            }
        }
        all.parts(t, &names, &ours)?;
        all.counters(t, &names, &ours, &free_table)?;
        all.gates(t, &ours, &free_call)?;
        Ok(all)
    }

    /// The columns, keys, indexes and everything else that's part of a table or a view.
    fn parts(&mut self, t: &mut impl GenericClient, names: &BTreeMap<u32, Name>, ours: &str) -> Result<()> {
        let of = format!("JOIN pg_class c ON c.oid = x.of JOIN pg_namespace n ON n.oid = c.relnamespace WHERE {ours}");
        let fields = format!(
            "SELECT a.attrelid::int8 AS of, a.attname AS name, format_type(a.atttypid, a.atttypmod) AS kind,
                    CASE WHEN a.attcollation NOT IN (0, y.typcollation) THEN a.attcollation::regcollation::text END AS collation,
                    a.attnotnull AS required, pg_get_expr(d.adbin, d.adrelid) AS default, a.attgenerated AS generated, a.attidentity AS identity,
                    CASE WHEN a.attstorage <> y.typstorage THEN
                        CASE a.attstorage WHEN 'p' THEN 'PLAIN' WHEN 'e' THEN 'EXTERNAL' WHEN 'x' THEN 'EXTENDED' ELSE 'MAIN' END END AS storage,
                    CASE a.attcompression WHEN 'l' THEN 'lz4' WHEN 'p' THEN 'pglz' END AS compression, col_description(c.oid, a.attnum) AS comment
             FROM pg_attribute a JOIN pg_type y ON y.oid = a.atttypid JOIN pg_class c ON c.oid = a.attrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
             WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND a.attnum > 0 AND NOT a.attisdropped AND {ours} ORDER BY a.attrelid, a.attnum"
        );
        for Of { of, it } in ask::<Of<Field>>(t, &fields)? {
            let Some(name) = names.get(&of) else { continue };
            if let Some(table) = self.tables.get_mut(name) {
                table.fields.push(it);
            } else if let Some(view) = self.views.get_mut(name) {
                view.fields.push(it);
            }
        }
        let rules = format!(
            "SELECT x.* FROM (SELECT conrelid::int8 AS of, conname AS name, pg_get_constraintdef(oid) AS definition FROM pg_constraint
                              WHERE contype IN ('p', 'u', 'c', 'x') ORDER BY conrelid, contype = 'c', conname) AS x {of}"
        );
        for Of { of, it } in ask::<Of<Rule>>(t, &rules)? {
            if let Some(table) = names.get(&of).and_then(|name| self.tables.get_mut(name)) {
                table.rules.push(it);
            }
        }
        // The name of the other table is cut out, because in a release it can be somewhere else for a moment.
        let links = format!(
            "SELECT x.of, x.name, json_build_object('schema', tn.nspname, 'name', t.relname) AS to,
                    substr(x.sql, 1, x.at - 1) AS head, substr(x.sql, x.at + length(x.middle)) AS tail, x.comment
             FROM (SELECT *, position(middle || '(' IN sql) AS at
                   FROM (SELECT conrelid::int8 AS of, conname AS name, confrelid, pg_get_constraintdef(oid) AS sql,
                                obj_description(oid, 'pg_constraint') AS comment,
                                ' REFERENCES ' || confrelid::regclass AS middle
                         FROM pg_constraint WHERE contype = 'f' AND conparentid = 0) AS y) AS x
             JOIN pg_class t ON t.oid = x.confrelid JOIN pg_namespace tn ON tn.oid = t.relnamespace {of} AND x.at > 0 ORDER BY x.of, x.name"
        );
        for Of { of, it } in ask::<Of<Link>>(t, &links)? {
            if let Some(table) = names.get(&of).and_then(|name| self.tables.get_mut(name)) {
                table.links.push(it);
            }
        }
        let indexes = format!(
            "SELECT x.of, x.name, x.unique, substr(x.sql, length(x.start) + 1) AS rest
             FROM (SELECT i.indrelid::int8 AS of, ic.relname AS name, i.indisunique AS unique, pg_get_indexdef(i.indexrelid) AS sql,
                          format('CREATE %sINDEX %I ON %s ', CASE WHEN i.indisunique THEN 'UNIQUE ' END, ic.relname, i.indrelid::regclass) AS start
                   FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid WHERE i.indisvalid
                   AND NOT EXISTS (SELECT FROM pg_constraint k WHERE k.conindid = i.indexrelid AND k.contype IN ('p', 'u', 'x'))) AS x
             {of} AND starts_with(x.sql, x.start) ORDER BY x.of, x.name"
        );
        for Of { of, it } in ask::<Of<Index>>(t, &indexes)? {
            let Some(name) = names.get(&of) else { continue };
            if let Some(table) = self.tables.get_mut(name) {
                table.indexes.push(it);
            } else if let Some(view) = self.views.get_mut(name) {
                view.indexes.push(it);
            }
        }
        let triggers = format!(
            "SELECT x.* FROM (SELECT tgrelid::int8 AS of, tgname AS name, pg_get_triggerdef(oid) AS definition, tgenabled AS enabled
                              FROM pg_trigger WHERE NOT tgisinternal ORDER BY tgrelid, tgname) AS x {of}"
        );
        for Of { of, it } in ask::<Of<Trigger>>(t, &triggers)? {
            let Some(name) = names.get(&of) else { continue };
            if let Some(table) = self.tables.get_mut(name) {
                table.triggers.push(it);
            } else if let Some(view) = self.views.get_mut(name) {
                view.triggers.push(it);
            }
        }
        let statistics = format!(
            "SELECT x.* FROM (SELECT s.stxrelid::int8 AS of, json_build_object('schema', sn.nspname, 'name', s.stxname) AS name,
                                     pg_get_statisticsobjdef(s.oid) AS definition
                              FROM pg_statistic_ext s JOIN pg_namespace sn ON sn.oid = s.stxnamespace ORDER BY s.stxrelid, s.stxname) AS x {of}"
        );
        for Of { of, it } in ask::<Of<Statistic>>(t, &statistics)? {
            if let Some(table) = names.get(&of).and_then(|name| self.tables.get_mut(name)) {
                table.statistics.push(it);
            }
        }
        let rights = format!(
            "SELECT x.of, nullif(x.grantee, 0)::regrole::text AS role, r.rolname AS who, x.what, x.column, x.more
             FROM (SELECT c.oid::int8 AS of, a.grantee, a.privilege_type AS what, NULL AS column, a.is_grantable AS more
                   FROM pg_class c CROSS JOIN LATERAL aclexplode(coalesce(c.relacl, CASE WHEN
                       EXISTS (SELECT FROM pg_attribute b WHERE b.attrelid = c.oid AND b.attacl IS NOT NULL) THEN acldefault('r', c.relowner) END)) a
                   UNION ALL
                   SELECT b.attrelid::int8, a.grantee, a.privilege_type, b.attname, a.is_grantable
                   FROM pg_attribute b CROSS JOIN LATERAL aclexplode(b.attacl) a) AS x
             LEFT JOIN pg_roles r ON r.oid = x.grantee {of}"
        );
        for Of { of, it } in ask::<Of<Right>>(t, &rights)? {
            if let Some(hands) = names.get(&of).and_then(|name| self.hands.get_mut(name)) {
                hands.rights.insert(it);
            }
        }
        Ok(())
    }

    /// Who may do what with schemas, sequences and functions.
    fn gates(&mut self, t: &mut impl GenericClient, ours: &str, free: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Gate {
            schema: String,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            call: Option<String>,
            number: u32,
            #[serde(flatten)]
            hands: Hands,
        }
        let sql = format!(
            "SELECT x.schema, x.name, x.call, x.number::int8 AS number, pg_get_userbyid(x.owner) AS owner, x.acl IS NOT NULL AS said,
                    coalesce((SELECT json_agg(json_build_object('who', r.rolname, 'what', a.privilege_type, 'more', a.is_grantable))
                              FROM aclexplode(coalesce(x.acl, x.usual)) a LEFT JOIN pg_roles r ON r.oid = a.grantee), '[]') AS rights
             FROM (SELECT n.nspname AS schema, NULL AS name, NULL AS call, n.oid AS number, n.nspowner AS owner, n.nspacl AS acl,
                          NULL::aclitem[] AS usual
                   FROM pg_namespace n WHERE {ours} AND {}
                   UNION ALL
                   SELECT n.nspname, c.relname, NULL, c.oid, c.relowner, c.relacl, NULL
                   FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'S' AND {ours} AND {}
                   UNION ALL
                   SELECT n.nspname, NULL, {CALL}, p.oid, p.proowner, p.proacl, acldefault('f', p.proowner)
                   FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE p.prokind <> 'a' AND {ours} AND {free}) AS x",
            self::free("pg_namespace", "n.oid"),
            self::free("pg_class", "c.oid")
        );
        for Gate { schema, name, call, number, hands } in ask(t, &sql)? {
            let on = match (name, call) {
                (Some(name), _) => {
                    let name = Name::new(&schema, &name);
                    let on = format!("SEQUENCE {}", name.sql());
                    self.hands.insert(name, hands);
                    on
                }
                (None, Some(call)) => {
                    let on = format!("ROUTINE {call}");
                    self.callers.insert(call, hands);
                    on
                }
                (None, None) => {
                    let on = format!("SCHEMA {}", quote_ident(&schema));
                    self.doors.insert(schema, hands);
                    on
                }
            };
            self.marks.insert(on, number);
        }
        self.marks.extend(self.numbers.iter().map(|(name, number)| (name.sql(), *number)));
        self.promises = t.query_one("SELECT EXISTS (SELECT FROM pg_default_acl)", &[]).map_err(refused)?.get(0);
        Ok(())
    }

    /// The sequences, and to which column they belong.
    fn counters(&mut self, t: &mut impl GenericClient, names: &BTreeMap<u32, Name>, ours: &str, free: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Found {
            number: u32,
            /// Whether this login may read it, or at least use it.
            readable: bool,
            usable: bool,
            #[serde(default)]
            of: Option<u32>,
            #[serde(default)]
            column: Option<String>,
            /// Whether the default of that column is the next number, and nothing else.
            #[serde(default)]
            counts: Option<bool>,
            /// Whether Postgres made it together with that column.
            #[serde(default)]
            built_in: Option<bool>,
            #[serde(flatten)]
            counter: Counter,
        }
        let sql = format!(
            "SELECT c.oid::int8 AS number, has_sequence_privilege(c.oid, 'SELECT') AS readable, has_sequence_privilege(c.oid, 'USAGE') AS usable,
                    d.refobjid::int8 AS of, a.attname AS column,
                    pg_get_expr(f.adbin, f.adrelid) = format('nextval(%L::regclass)', c.oid::regclass) AS counts, d.deptype = 'i' AS built_in,
                    json_build_object('schema', n.nspname, 'name', c.relname) AS name, format_type(s.seqtypid, NULL) AS kind,
                    s.seqstart AS start, s.seqincrement AS step, s.seqmin AS low, s.seqmax AS high, s.seqcache AS cache, s.seqcycle AS cycle
             FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid JOIN pg_namespace n ON n.oid = c.relnamespace
             LEFT JOIN pg_depend d ON d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.refclassid = 'pg_class'::regclass
                                   AND d.refobjsubid > 0 AND d.deptype IN ('a', 'i')
             LEFT JOIN pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid
             LEFT JOIN pg_attrdef f ON f.adrelid = d.refobjid AND f.adnum = d.refobjsubid
             WHERE {ours} AND {free}"
        );
        let mut found: Vec<Found> = ask(t, &sql)?;
        #[derive(Deserialize)]
        struct Place {
            number: u32,
            last: i64,
            called: bool,
        }
        let places = found.iter().filter_map(|Found { number, readable, usable, counter, .. }| {
            let last = format!("pg_sequence_last_value({number}::oid::regclass)");
            Some(match (readable, usable) {
                (true, _) => {
                    format!("SELECT {number}::int8 AS number, last_value AS last, is_called AS called FROM {}", counter.name.sql())
                }
                (_, true) => {
                    format!("SELECT {number}::int8 AS number, coalesce({last}, {}) AS last, {last} IS NOT NULL AS called", counter.start)
                }
                _ => return None,
            })
        });
        let places: Vec<String> = places.collect();
        let places: Vec<Place> = if places.is_empty() { Vec::new() } else { ask(t, &places.join(" UNION ALL "))? };
        for Place { number, last, called } in places {
            if let Some(found) = found.iter_mut().find(|found| found.number == number) {
                (found.counter.last, found.counter.called) = (last, called);
                // Postgres doesn't tell this login where one starts that nobody used yet.
                found.counter.hidden = !found.readable && !called;
            }
        }
        for Found { of, column, counts, built_in, counter, readable, usable, .. } in found {
            let counter = if readable || usable { counter } else { Counter { last: counter.start, hidden: true, ..counter } };
            let owner = of.and_then(|of| names.get(&of));
            let table = owner.and_then(|table| self.tables.get_mut(table));
            let field = table.and_then(|table| table.fields.iter_mut().find(|field| Some(&field.name) == column.as_ref()));
            let counts = counts == Some(true);
            match field {
                Some(field) if counts || built_in == Some(true) => {
                    (field.counts, field.counter) = (counts && field.identity.is_empty(), Some(counter));
                }
                // The column does something else with it as well, so it's made on its own.
                _ => {
                    self.owned.extend(owner.cloned().zip(column).map(|owner| (counter.name.clone(), owner)));
                    self.counters.insert(counter.name.clone(), counter);
                }
            }
        }
        Ok(())
    }

    /// Whether there's a table or view with this name.
    pub fn has(&self, name: &Name) -> bool {
        self.numbers.contains_key(name)
    }

    /// Whether this is something with rows of its own, that someone can read.
    pub fn keeps_rows(&self, name: &Name) -> bool {
        self.tables.contains_key(name) || self.views.get(name).is_some_and(View::keeps_rows)
    }

    /// Everything that someone can have rights to, by what it's called when those are given or taken: "SCHEMA silver", for example.
    pub fn guarded(&self) -> BTreeMap<String, Guarded<'_>> {
        let things = self.hands.iter().map(|(name, hands)| {
            let on = if self.has(name) { name.sql() } else { format!("SEQUENCE {}", name.sql()) };
            (on, name.to_string(), hands)
        });
        let schemas = self.doors.iter().map(|(name, hands)| (format!("SCHEMA {}", quote_ident(name)), format!("the schema {name}"), hands));
        let routines = self.callers.iter().map(|(call, hands)| (format!("ROUTINE {call}"), format!("the function {call}"), hands));
        let all = things.chain(schemas).chain(routines);
        all.map(|(on, about, hands)| (on.clone(), Guarded { about, number: self.marks.get(&on).copied(), hands })).collect()
    }

    /// The columns of a table or a view.
    pub fn columns(&self, name: &Name) -> Option<Vec<Column>> {
        self.tables.get(name).map(Table::columns).or_else(|| self.views.get(name).map(View::columns))
    }
}

fn types(t: &mut impl GenericClient, all: &mut Blueprint, ours: &str, free: &str) -> Result<()> {
    #[derive(Deserialize)]
    struct Kind {
        number: u32,
        name: Name,
        #[serde(default)]
        definition: Option<String>,
    }
    let sql = format!(
        "SELECT y.oid::int8 AS number, json_build_object('schema', n.nspname, 'name', y.typname) AS name, CASE y.typtype
             WHEN 'e' THEN (SELECT format('TYPE %s AS ENUM (%s)', y.oid::regtype, string_agg(quote_literal(l.enumlabel), ', ' ORDER BY l.enumsortorder))
                            FROM pg_enum l WHERE l.enumtypid = y.oid)
             WHEN 'd' THEN format('DOMAIN %s AS %s', y.oid::regtype, format_type(y.typbasetype, y.typtypmod))
                 || CASE WHEN y.typcollation NOT IN (0, b.typcollation) THEN ' COLLATE ' || y.typcollation::regcollation ELSE '' END
                 || CASE WHEN y.typnotnull THEN ' NOT NULL' ELSE '' END
                 || coalesce(' DEFAULT ' || coalesce(pg_get_expr(y.typdefaultbin, 'pg_type'::regclass), quote_literal(y.typdefault)), '')
                 || coalesce((SELECT string_agg(format(' CONSTRAINT %I %s', k.conname, pg_get_constraintdef(k.oid)), '' ORDER BY k.conname)
                              FROM pg_constraint k WHERE k.contypid = y.oid AND k.contype = 'c'), '')
             WHEN 'c' THEN (SELECT format('TYPE %s AS (%s)', y.oid::regtype,
                                          string_agg(format('%I %s', a.attname, format_type(a.atttypid, a.atttypmod))
                                              || CASE WHEN a.attcollation NOT IN (0, u.typcollation)
                                                      THEN ' COLLATE ' || a.attcollation::regcollation ELSE '' END, ', ' ORDER BY a.attnum))
                            FROM pg_attribute a JOIN pg_type u ON u.oid = a.atttypid
                            WHERE a.attrelid = y.typrelid AND a.attnum > 0 AND NOT a.attisdropped)
             END AS definition
         FROM pg_type y JOIN pg_namespace n ON n.oid = y.typnamespace LEFT JOIN pg_type b ON b.oid = y.typbasetype
         WHERE y.typtype IN ('e', 'd', 'c', 'r') AND (y.typrelid = 0 OR (SELECT relkind = 'c' FROM pg_class WHERE oid = y.typrelid))
         AND {ours} AND {free}"
    );
    for Kind { number, name, definition } in ask(t, &sql)? {
        all.marks.insert(format!("TYPE {}", name.sql()), number);
        match definition {
            Some(definition) => drop(all.types.insert(name, definition)),
            None => drop(all.odd.insert(name, "it's a kind of type that Gremlin doesn't know".into())),
        }
    }
    Ok(())
}

/// Something to make, in one go.
pub struct Item {
    /// How people call it.
    pub about: String,
    pub name: Option<Name>,
    pub sql: Vec<String>,
}

impl Item {
    pub fn new(about: impl Into<String>, name: Option<&Name>, sql: Vec<String>) -> Self {
        Self { about: about.into(), name: name.cloned(), sql }
    }
}

/// Makes all of these. Some of them need others that come later in the list, so what doesn't work gets another turn as
/// long as something else did. Returns what never worked, and why.
pub fn make_all(client: &mut impl GenericClient, mut items: Vec<Item>) -> Result<Vec<(Item, anyhow::Error)>> {
    loop {
        let (had, mut left) = (items.len(), Vec::new());
        for item in items {
            let mut part = client.transaction().map_err(refused)?;
            match item.sql.iter().try_for_each(|sql| part.batch_execute(sql)).map_err(refused) {
                Ok(()) => part.commit().map_err(refused)?,
                Err(error) => {
                    part.rollback().map_err(refused)?;
                    left.push((item, error));
                }
            }
        }
        if left.is_empty() || left.len() == had {
            return Ok(left);
        }
        items = left.into_iter().map(|(item, _)| item).collect();
    }
}

impl Blueprint {
    /// Everything that can be made before there are any rows. Only what's needed for what comes after it.
    pub fn frame(&self) -> Vec<Item> {
        let mut items = Vec::new();
        for (schema, comment) in &self.schemas {
            let mut sql = vec![format!("CREATE SCHEMA IF NOT EXISTS {}", quote_ident(schema))];
            sql.extend(comment.is_some().then(|| say(&format!("SCHEMA {}", quote_ident(schema)), comment)));
            items.push(Item::new(format!("the schema {schema}"), None, sql));
        }
        for (extension, schema) in &self.extensions {
            // One that has a schema of its own makes that itself.
            let named = self.schemas.contains_key(schema) || schema == "pg_catalog";
            let schema = if named { format!(" SCHEMA {}", quote_ident(schema)) } else { String::new() };
            let sql = format!("CREATE EXTENSION IF NOT EXISTS {}{schema}", quote_ident(extension));
            items.push(Item::new(format!("the extension {extension}"), None, vec![sql]));
        }
        let types = self.types.iter().map(|(name, sql)| Item::new(format!("the type {name}"), None, vec![format!("CREATE {sql}")]));
        let counters = self
            .counters
            .iter()
            .map(|(name, counter)| Item::new(format!("the sequence {name}"), None, vec![counter.create(name), counter.put(name)]));
        let tables = self.tables.iter().map(|(name, table)| Item::new(name.to_string(), Some(name), table.create(name)));
        let routines = self.routines.iter().map(|(call, routine)| Item::new(call, None, routine.create()));
        items.into_iter().chain(types).chain(counters).chain(tables).chain(routines).collect()
    }

    /// What comes after the rows: keys and indexes first, because the links between tables need those.
    pub fn finish(&self) -> Vec<Item> {
        let keys = self.tables.iter().map(|(name, table)| Item::new(name.to_string(), Some(name), table.finish(name)));
        let links = self.tables.iter().flat_map(|(name, table)| {
            table
                .links
                .iter()
                .map(move |link| Item::new(format!("the link from {name} to {}", link.to), None, vec![link.add(name, &link.to)]))
        });
        let views = self.views.iter().map(|(name, view)| Item::new(name.to_string(), Some(name), view.create(name)));
        let extras = self.tables.iter().filter(|(_, table)| !table.triggers.is_empty() || !table.statistics.is_empty());
        let extras = extras.map(|(name, table)| Item::new(format!("the triggers of {name}"), None, table.extras(name)));
        let owned = self.owned.keys().map(|name| Item::new(format!("the sequence {name}"), None, self.own(name).into_iter().collect()));
        keys.chain(links).chain(views).chain(extras).chain(owned).filter(|item| !item.sql.is_empty()).collect()
    }

    /// Makes all of it, in an empty database. `fill` puts the rows in, at the moment for that. Returns what never worked, and why.
    pub fn make(
        &self,
        t: &mut postgres::Transaction,
        fill: impl FnOnce(&mut postgres::Transaction) -> Result<()>,
    ) -> Result<Vec<(Item, anyhow::Error)>> {
        // A function can need a view, and those only come after the rows.
        let (mut left, later): (Vec<_>, Vec<_>) = make_all(t, self.frame())?.into_iter().partition(|(item, _)| item.name.is_some());
        fill(t)?;
        left.extend(make_all(t, later.into_iter().map(|(item, _)| item).chain(self.finish()).collect())?);
        Ok(left)
    }

    /// Lets a sequence go away with its column again.
    pub fn own(&self, name: &Name) -> Option<String> {
        let (table, column) = self.owned.get(name)?;
        Some(format!("ALTER SEQUENCE {} OWNED BY {}.{}", name.sql(), table.sql(), quote_ident(column)))
    }
}

/// What stands for everything in a table, whatever the order of its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Print {
    pub rows: u64,
    values: String,
}

/// Two numbers for a row that's called row_of_gremlin. Together, they're only the same for the same row. With a star, it's
/// always the row, even if there's a column with that name.
pub const HASHES: &str = "hashtextextended((row_of_gremlin.*)::text, 0) AS h1, hashtextextended((row_of_gremlin.*)::text, 7) AS h2";

/// Looks at every row, in a transaction that has the settings of PLAIN.
pub fn print(t: &mut impl GenericClient, name: &Name) -> Result<Print> {
    let sql = format!(
        "SELECT count(*), concat_ws(' ', coalesce(sum(h1), 0), coalesce(sum(h2), 0)) FROM (SELECT {HASHES} FROM {} AS row_of_gremlin) AS hashed",
        name.sql()
    );
    let row = t.query_one(&sql, &[]).map_err(refused)?;
    Ok(Print { rows: row.get::<_, i64>(0).unsigned_abs(), values: row.get(1) })
}

/// Copies every row of a table to another one, which can be on another server. Both are in a transaction that has the
/// settings of PLAIN. `fields` are the columns that take a value.
pub fn pour(from: &mut impl GenericClient, name: &Name, to: &mut impl GenericClient, into: &Name, fields: &str) -> Result<u64> {
    if fields.is_empty() {
        // There's nothing to say about these rows, except how many there are.
        let rows = from.query_one(&format!("SELECT count(*) FROM {}", name.sql()), &[]).map_err(refused)?.get::<_, i64>(0);
        let sql = format!("INSERT INTO {} SELECT FROM generate_series(1, $1::int8)", into.sql());
        return to.execute(&sql, &[&rows]).map_err(refused);
    }
    let mut source = from.copy_out(&format!("COPY (SELECT {fields} FROM {}) TO STDOUT", name.sql())).map_err(refused)?;
    let mut sink = to.copy_in(&format!("COPY {} ({fields}) FROM STDIN", into.sql())).map_err(refused)?;
    loop {
        let part = source.fill_buf().map_err(moving)?;
        if part.is_empty() {
            break;
        }
        sink.write_all(part).map_err(moving)?;
        let size = part.len();
        source.consume(size);
    }
    sink.finish().map_err(refused)
}

/// What went wrong on the way from one server to another, in the words of Postgres if it said something.
fn moving(error: std::io::Error) -> anyhow::Error {
    match error.downcast::<postgres::Error>() {
        Ok(error) => refused(error),
        Err(error) => error.into(),
    }
}

/// Which relations every view shows something of, as Postgres sees it. By view.
pub fn shows(t: &mut impl GenericClient) -> Result<BTreeMap<Name, BTreeSet<Name>>> {
    #[derive(Deserialize)]
    struct Pair {
        view: Name,
        of: Name,
    }
    let name = |n: &str, c: &str| format!("json_build_object('schema', {n}.nspname, 'name', {c}.relname)::jsonb");
    let sql = format!(
        "SELECT DISTINCT {} AS view, {} AS of FROM pg_rewrite w JOIN pg_class v ON v.oid = w.ev_class AND v.relkind IN ('v', 'm')
         JOIN pg_namespace vn ON vn.oid = v.relnamespace
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = w.oid AND d.refclassid = 'pg_class'::regclass AND d.refobjid <> v.oid
         JOIN pg_class t ON t.oid = d.refobjid JOIN pg_namespace tn ON tn.oid = t.relnamespace WHERE {}",
        name("vn", "v"),
        name("tn", "t"),
        ours().replace("n.", "vn.")
    );
    let mut all: BTreeMap<Name, BTreeSet<Name>> = BTreeMap::new();
    for Pair { view, of } in ask(t, &sql)? {
        all.entry(view).or_default().insert(of);
    }
    Ok(all)
}

/// An index that keeps what a function said about every row.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Leaning {
    pub table: Name,
    pub index: String,
    /// Whether this login may make it again.
    pub ours: bool,
    /// Nothing when it's something else than a function, such as an operator that someone made.
    call: Option<String>,
}

/// The indexes that have something to do with any of these functions, also when that's by way of another function.
pub fn leaning(t: &mut impl GenericClient, routines: &BTreeMap<String, Routine>, changed: &BTreeSet<String>) -> Result<BTreeSet<Leaning>> {
    if changed.is_empty() {
        return Ok(BTreeSet::new());
    }
    // Postgres doesn't always know which functions another one uses, so this goes by their names.
    let bare = |call: &String| {
        let name = call.split('(').next().unwrap_or(call);
        name.rsplit('.').next().unwrap_or(name).trim_matches('"').to_lowercase()
    };
    let mut all = changed.clone();
    loop {
        let names: BTreeSet<String> = all.iter().map(bare).collect();
        let uses = |routine: &Routine| {
            let text = routine.definition.to_lowercase();
            names.iter().any(|name| text.contains(name))
        };
        let more: Vec<String> =
            routines.iter().filter(|(call, routine)| !all.contains(*call) && uses(routine)).map(|(call, _)| call.clone()).collect();
        if more.is_empty() {
            break;
        }
        all.extend(more);
    }
    let sql = format!(
        "SELECT DISTINCT jsonb_build_object('schema', n.nspname, 'name', c.relname) AS table, x.relname AS index,
                pg_has_role(c.relowner, 'USAGE') AS ours,
                (SELECT {CALL} FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
                 WHERE d.refclassid = 'pg_proc'::regclass AND p.oid = d.refobjid) AS call
         FROM pg_depend d JOIN pg_index i ON i.indexrelid = d.objid JOIN pg_class x ON x.oid = i.indexrelid AND x.relkind = 'i'
         JOIN pg_class c ON c.oid = i.indrelid JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE d.classid = 'pg_class'::regclass AND d.refobjid >= 16384
         AND d.refclassid IN ('pg_proc'::regclass, 'pg_operator'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass)
         AND NOT EXISTS (SELECT FROM pg_depend e WHERE e.classid = d.refclassid AND e.objid = d.refobjid AND e.deptype = 'e') AND {}",
        ours()
    );
    let found: Vec<Leaning> = ask(t, &sql)?;
    let found = found.into_iter().filter(|index| index.call.as_ref().is_none_or(|call| all.contains(call)));
    // One index can use more than one of them.
    Ok(found.map(|index| Leaning { call: None, ..index }).collect())
}

/// What every view and function needs, as Postgres sees it, by the words of `marks`. When something like that goes away with
/// everything that needs it, these go along.
pub fn needs(t: &mut impl GenericClient) -> Result<BTreeMap<String, BTreeSet<String>>> {
    #[derive(Deserialize)]
    struct Pair {
        #[serde(default)]
        view: Option<Name>,
        #[serde(default)]
        call: Option<String>,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        of: Option<Name>,
        #[serde(default)]
        of_call: Option<String>,
    }
    let name = |c: &str| format!("jsonb_build_object('schema', n.nspname, 'name', {c})");
    let (relation, kind) = (name("c.relname"), name("y.typname"));
    let sql = format!(
        "SELECT DISTINCT CASE d.classid WHEN 'pg_rewrite'::regclass THEN
                    (SELECT {relation} FROM pg_rewrite w JOIN pg_class c ON c.oid = w.ev_class JOIN pg_namespace n ON n.oid = c.relnamespace
                     WHERE w.oid = d.objid) END AS view,
                CASE d.classid WHEN 'pg_proc'::regclass THEN
                    (SELECT {CALL} FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE p.oid = d.objid) END AS call, r.*
         FROM pg_depend d CROSS JOIN LATERAL (
             SELECT CASE c.relkind WHEN 'c' THEN 'TYPE ' WHEN 'S' THEN 'SEQUENCE ' END AS kind, {relation} AS of, NULL AS of_call
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.oid = CASE d.refclassid WHEN 'pg_class'::regclass THEN d.refobjid WHEN 'pg_type'::regclass THEN
                 (SELECT coalesce(e.typrelid, y.typrelid) FROM pg_type y LEFT JOIN pg_type e ON e.typarray = y.oid WHERE y.oid = d.refobjid) END
             UNION ALL
             SELECT 'TYPE ', {kind}, NULL FROM pg_type y JOIN pg_namespace n ON n.oid = y.typnamespace
             WHERE d.refclassid = 'pg_type'::regclass AND y.typrelid = 0 AND d.refobjid IN (y.oid, y.typarray)
             UNION ALL
             SELECT NULL, NULL, {CALL} FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE d.refclassid = 'pg_proc'::regclass AND p.oid = d.refobjid
         ) AS r
         WHERE d.classid IN ('pg_rewrite'::regclass, 'pg_proc'::regclass) AND d.refobjid >= 16384"
    );
    let words = |kind: Option<String>, name: Option<Name>, call: Option<String>| {
        name.map(|name| kind.unwrap_or_default() + &name.sql()).or(call.map(|call| format!("ROUTINE {call}")))
    };
    let mut all: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for Pair { view, call, kind, of, of_call } in ask(t, &sql)? {
        if let Some((it, of)) = words(None, view, call).zip(words(kind, of, of_call))
            && it != of
        {
            all.entry(it).or_default().insert(of);
        }
    }
    Ok(all)
}

/// Does something in a transaction in which every name and value is written down in the same way.
pub fn plainly<T>(client: &mut Client, read_only: bool, work: impl FnOnce(&mut postgres::Transaction) -> Result<T>) -> Result<T> {
    let builder = client.build_transaction().read_only(read_only);
    let mut t =
        if read_only { builder.isolation_level(postgres::IsolationLevel::RepeatableRead) } else { builder }.start().map_err(refused)?;
    t.batch_execute(PLAIN).map_err(refused)?;
    let result = work(&mut t)?;
    t.commit().map_err(refused)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_knows_where_it_leads() {
        let columns = |tail: &str| {
            Link {
                tail: tail.into(),
                ..serde_json::from_value(serde_json::json!({"name": "a", "to": {"schema": "b", "name": "c"}, "head": "", "tail": ""}))
                    .unwrap()
            }
            .columns()
        };
        assert_eq!(columns("(id) ON DELETE CASCADE"), ["id"]);
        assert_eq!(columns("(id, \"a, (b)\", \"say \"\"hi\"\"\")"), ["id", "\"a, (b)\"", "\"say \"\"hi\"\"\""]);
    }
}
