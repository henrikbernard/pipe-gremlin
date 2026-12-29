//! What the SQL of a model makes each of its columns out of, back to the columns of the tables that it reads. DuckDB itself says how
//! the SQL is put together. So a name in there is never taken for the same name in another table.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use duckdb::Connection;
use serde_json::Value as Json;

use crate::production::{boil_down, parse};

/// Functions that only write a value in another way.
const REWRITES: [&str; 7] = ["trim", "ltrim", "rtrim", "lower", "lcase", "upper", "ucase"];
/// What looks like a column, but DuckDB fills it in by itself.
const FILLED_IN: [&str; 11] = [
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "localtime",
    "localtimestamp",
    "session_user",
    "user",
];

/// A table that a model can read.
pub struct Table {
    pub id: String,
    /// What it's called in the SQL.
    pub sql: String,
    /// The names of its columns, when it's possible to find those out.
    pub columns: Option<Vec<String>>,
}

/// Columns of those tables: the id of the table, and the name of the column in small letters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origins(BTreeSet<(String, String)>);

impl Origins {
    pub fn has(&self, table: &str, column: &str) -> bool {
        self.0.contains(&(table.to_string(), column.to_lowercase()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether this column is the only one.
    pub fn is_only(&self, table: &str, column: &str) -> bool {
        self.0.len() == 1 && self.has(table, column)
    }

    /// Whether all of them are in this table.
    pub fn is_all_of(&self, table: &str) -> bool {
        self.0.iter().all(|(own, _)| own == table)
    }

    /// Whether some column is in both.
    pub fn meets(&self, other: &Self) -> bool {
        !self.0.is_disjoint(&other.0)
    }

    /// Those of both, unless one of them has none.
    fn or(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() { Self::default() } else { Self(self.0.into_iter().chain(other.0).collect()) }
    }
}

/// What a model makes one of its columns out of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Made {
    /// Everything that it's worked out from.
    pub from: Origins,
    /// What this is only another name for. Empty when there's more to it.
    pub same: Origins,
    /// The same, but it can also be written in another way, as in `cast(id as varchar) as order_id`.
    pub kept: Origins,
    /// The functions that it takes for that, such as `max`.
    pub uses: BTreeSet<String>,
    /// Whether the SQL doesn't really say so. Then it can be any of those, or something else.
    pub is_open: bool,
}

impl Made {
    fn of(table: &str, column: &str) -> Self {
        let from = Origins(BTreeSet::from([(table.to_string(), column.to_string())]));
        Self { same: from.clone(), kept: from.clone(), from, ..Self::default() }
    }

    /// The same value, but written in another way.
    fn rewritten(self) -> Self {
        Self { same: Origins::default(), ..self }
    }

    /// Something that's made out of it.
    fn more(self) -> Self {
        Self { same: Origins::default(), kept: Origins::default(), ..self }
    }

    /// Something that nobody knows more about than that it can be made out of this.
    fn any(self) -> Self {
        Self { is_open: true, ..self.more() }
    }

    /// Something that's made out of both.
    fn and(mut self, mut other: Self) -> Self {
        self.from.0.append(&mut other.from.0);
        self.uses.append(&mut other.uses);
        Self { is_open: self.is_open || other.is_open, ..self }.more()
    }

    /// One in some rows, and the other in the rest.
    fn or(mut self, mut other: Self) -> Self {
        self.from.0.append(&mut other.from.0);
        self.uses.append(&mut other.uses);
        let (same, kept) = (self.same.or(other.same), self.kept.or(other.kept));
        Self { from: self.from, same, kept, uses: self.uses, is_open: self.is_open || other.is_open }
    }
}

/// What a model does with the tables that it reads.
#[derive(Debug, Default)]
pub struct Recipe {
    columns: BTreeMap<String, Made>,
    /// What a column is made out of when the SQL doesn't say anything about it.
    other: Made,
    /// Every column that it does something with, and more than just passing it on.
    pub works: Origins,
    /// What has to be the same in the rows that it puts together. Every JOIN has a list of its own.
    pub joins: Vec<Vec<(Made, Made)>>,
    /// Whether it puts the rows of some queries under each other.
    pub is_stacked: bool,
    /// Whether it's impossible to tell from the SQL, such as when it's not just a query.
    pub is_open: bool,
}

impl Recipe {
    /// Reads all of the queries that a model can have. A later run can do something else than the first one.
    pub fn read(conn: &Connection, queries: &[&str], tables: &[Table]) -> Self {
        let reader = Reader::new(conn, tables);
        let everything = tables.iter().fold(Made::default(), |all, table| all.and(table.shape().all())).any();
        let read = |sql: &&str| Some(reader.query(&parse(conn, sql).ok()?["statements"][0]["node"], &Scope::default()));
        let Some(shapes) = queries.iter().map(read).collect::<Option<Vec<Shape>>>() else {
            return Self { works: everything.from.clone(), other: everything, is_open: true, ..Self::default() };
        };
        let mut recipe = Self { other: Made::default().any(), ..Self::default() };
        for (name, _) in shapes.iter().flat_map(|shape| &shape.columns) {
            let made = shapes.iter().filter_map(|shape| shape.known(name).or_else(|| shape.maybe(name))).reduce(Made::or);
            recipe.columns.insert(name.clone(), made.unwrap_or_default());
        }
        for shape in shapes {
            if let Some(Rest::Any(made)) = shape.rest {
                recipe.other = recipe.other.and(made);
            }
        }
        recipe.works = reader.works.take();
        recipe.joins = reader.joins.take();
        recipe.is_stacked = reader.is_stacked.get();
        recipe
    }

    /// Whether it needs this column of a table for anything, as far as the SQL says.
    pub fn reads(&self, table: &str, column: &str) -> bool {
        let made = self.columns.values().chain([&self.other]).chain(self.joins.iter().flatten().flat_map(|(one, other)| [one, other]));
        self.works.has(table, column) || made.into_iter().any(|made| made.from.has(table, column))
    }

    /// What it makes this column out of.
    pub fn made(&self, column: &str) -> &Made {
        self.columns.get(&column.to_lowercase()).unwrap_or(&self.other)
    }
}

/// The columns of a query or a table, in order. One without a name of its own is called "".
#[derive(Clone, Default, PartialEq)]
struct Shape {
    columns: Vec<(String, Made)>,
    /// What's behind any other name, when there can be more columns than those.
    rest: Option<Rest>,
}

#[derive(Clone, PartialEq)]
enum Rest {
    /// A column of this table.
    Of(String),
    /// Nobody knows which part of this.
    Any(Made),
}

impl Shape {
    fn any(made: Made) -> Self {
        Self { columns: Vec::new(), rest: Some(Rest::Any(made)) }
    }

    fn known(&self, name: &str) -> Option<Made> {
        self.columns.iter().find(|(own, _)| own == name).map(|(_, made)| made.clone())
    }

    /// The columns without a name of their own.
    fn nameless(&self) -> impl Iterator<Item = Made> {
        self.columns.iter().filter(|(own, _)| own.is_empty()).map(|(_, made)| made.clone().any())
    }

    fn other(&self, name: &str) -> Option<Made> {
        let rest = self.rest.as_ref().map(|rest| match rest {
            Rest::Of(table) => Made::of(table, name),
            Rest::Any(made) => made.clone(),
        });
        let nameless = is_made_up(name).then(|| self.nameless());
        nameless.into_iter().flatten().chain(rest).reduce(Made::or)
    }

    /// What can be behind a name that isn't in there. DuckDB also has names for the columns without one of their own, but nobody knows
    /// which.
    fn maybe(&self, name: &str) -> Option<Made> {
        self.nameless().chain(self.other(name)).reduce(Made::or)
    }

    /// Another column. When there can be more of them before this one, one of those can already have that name.
    fn push(&mut self, name: String, made: Made) {
        let made = match self.other(&name) {
            Some(other) => made.or(other).any(),
            None => made,
        };
        self.columns.push((name, made));
    }

    /// There can be more columns, made out of this.
    fn add(&mut self, made: Made) {
        let known = Self { columns: Vec::new(), rest: self.rest.take() }.all();
        self.rest = Some(Rest::Any(known.and(made).any()));
    }

    /// Something that's made out of everything in there.
    fn all(self) -> Made {
        let rest = match self.rest {
            None => Made::default(),
            Some(Rest::Of(_)) => Made::default().any(),
            Some(Rest::Any(made)) => made,
        };
        self.columns.into_iter().fold(rest, |all, (_, made)| all.and(made))
    }

    /// The same, when every column has a name of its own. DuckDB calls the second "id" in a query "id_1".
    fn told_apart(mut self) -> Self {
        for i in 1..self.columns.len() {
            let (before, own) = self.columns.split_at_mut(i);
            let name = &mut own[0].0;
            let is_there = |name: &str| before.iter().any(|(other, _)| other == name);
            if !name.is_empty() && is_there(name) {
                let new = (1..).map(|n| format!("{name}_{n}")).find(|new| !is_there(new));
                name.clone_from(&new.unwrap_or_default());
            }
        }
        self
    }

    /// The same, when the first columns get these names.
    fn renamed(mut self, names: &[String]) -> Self {
        let unclear = match &self.rest {
            None => None,
            Some(Rest::Any(made)) if self.columns.is_empty() => Some(made.clone()),
            // There can be more columns before any of these.
            Some(_) => Some(self.clone().all().any()),
        };
        if let Some(made) = unclear.filter(|_| !names.is_empty()) {
            self.columns = names.iter().map(|name| (name.clone(), made.clone())).collect();
            self.rest = Some(Rest::Any(made));
        }
        for ((own, _), name) in self.columns.iter_mut().zip(names) {
            own.clone_from(name);
        }
        self
    }

    /// The rows of another query under these. That goes by where a column is in the list, unless it's BY NAME.
    fn over(self, other: Self, by_name: bool) -> Self {
        if by_name {
            let missing = |shape: &Self, name: &str| match name {
                "" => shape.clone().all().any(),
                _ => shape.known(name).or_else(|| shape.maybe(name)).unwrap_or_default(),
            };
            let mut columns: Vec<(String, Made)> =
                self.columns.iter().map(|(name, made)| (name.clone(), made.clone().or(missing(&other, name)))).collect();
            for (name, made) in &other.columns {
                if self.known(name).is_none() {
                    columns.push((name.clone(), missing(&self, name).or(made.clone())));
                }
            }
            // Without a name, nobody knows which ones go together, and so how many there are.
            let rest = [&self, &other].iter().any(|shape| shape.rest.is_some() || shape.nameless().next().is_some());
            return Self { columns, rest: rest.then(|| Rest::Any(self.all().and(other.all()).any())) };
        }
        if self.rest.is_none() && other.rest.is_none() && self.columns.len() == other.columns.len() {
            let both = self.columns.into_iter().zip(other.columns);
            return Self { columns: both.map(|((name, one), (_, other))| (name, one.or(other))).collect(), rest: None };
        }
        let other = other.all().any();
        let rest = self.rest.is_some().then(|| Rest::Any(self.clone().all().and(other.clone()).any()));
        Self { columns: self.columns.into_iter().map(|(name, made)| (name, made.or(other.clone()))).collect(), rest }
    }
}

impl Table {
    fn shape(&self) -> Shape {
        let Some(names) = &self.columns else { return Shape { columns: Vec::new(), rest: Some(Rest::Of(self.id.clone())) } };
        let names = names.iter().map(|name| name.to_lowercase());
        Shape { columns: names.map(|name| (name.clone(), Made::of(&self.id, &name))).collect(), rest: None }
    }
}

/// Something in a FROM.
#[derive(Clone)]
struct Source {
    called: String,
    /// The names that can be in front of that one.
    path: Vec<String>,
    shape: Shape,
    /// The columns that it has together with what's on its left, JOIN … USING, and with what's on its right.
    shared: BTreeSet<String>,
    lent: BTreeSet<String>,
}

impl Source {
    fn new(called: &str, shape: Shape) -> Self {
        Self { called: called.into(), path: Vec::new(), shape, shared: BTreeSet::new(), lent: BTreeSet::new() }
    }
}

/// What the names in a query mean.
#[derive(Default)]
struct Scope<'a> {
    /// The query that this one is in.
    above: Option<&'a Scope<'a>>,
    /// WITH … AS.
    named: Vec<(String, Shape)>,
    sources: Vec<Source>,
    /// The columns that it has so far. What comes next can use those too.
    given: Vec<(String, Made)>,
}

impl Scope<'_> {
    /// What a WITH calls this.
    fn query(&self, name: &str) -> Option<Shape> {
        let own = self.named.iter().rev().find(|(own, _)| own == name).map(|(_, shape)| shape.clone());
        own.or_else(|| self.above.and_then(|above| above.query(name)))
    }

    /// What these names mean here, and how many of them that takes. The rest is about something inside that column.
    fn find(&self, names: &[String]) -> Option<(Made, usize)> {
        // With the name of a table in front, and that one can also have names in front. DuckDB first tries it with all of those.
        for i in (1..names.len()).rev() {
            let own = self.sources.iter().filter(|source| source.called == names[i - 1] && source.path.ends_with(&names[..i - 1]));
            let made = own.filter_map(|source| source.shape.known(&names[i]).or_else(|| source.shape.other(&names[i]))).reduce(Made::or);
            if let Some(made) = made {
                return Some((made, i + 1));
            }
        }
        let name = names.first()?;
        // Only what's in a USING can be in more than one of them.
        let known = self.sources.iter().filter_map(|source| source.shape.known(name)).reduce(Made::or);
        let given = || self.given.iter().find(|(own, _)| own == name).map(|(_, made)| made.clone());
        let other = || self.sources.iter().filter_map(|source| source.shape.other(name)).reduce(Made::or).filter(|_| names.len() == 1);
        // The name of a table stands for everything in a row of it.
        let row = || self.sources.iter().find(|source| source.called == *name).map(|source| source.shape.clone().all());
        known.or_else(given).or_else(other).or_else(row).map(|made| (made, 1))
    }

    /// Something that's made out of everything that it reads.
    fn all(&self) -> Made {
        self.sources.iter().fold(Made::default(), |all, source| all.and(source.shape.clone().all()))
    }
}

struct Reader<'a> {
    /// The tables that it knows, by what they look like in a FROM.
    tables: HashMap<String, &'a Table>,
    works: RefCell<Origins>,
    joins: RefCell<Vec<Vec<(Made, Made)>>>,
    is_stacked: Cell<bool>,
}

impl<'a> Reader<'a> {
    fn new(conn: &Connection, tables: &'a [Table]) -> Self {
        let look = |table: &'a Table| {
            let tree = parse(conn, &format!("SELECT * FROM {}", table.sql)).ok()?;
            Some((look(&tree["statements"][0]["node"]["from_table"])?, table))
        };
        Self {
            tables: tables.iter().filter_map(look).collect(),
            works: RefCell::default(),
            joins: RefCell::default(),
            is_stacked: Cell::default(),
        }
    }

    fn query(&self, node: &Json, above: &Scope) -> Shape {
        let mut scope = Scope { above: Some(above), ..Scope::default() };
        for named in list(&node["cte_map"]["map"]) {
            let shape = self.query(&named["value"]["query_node"], &scope).renamed(&names(&named["value"]["aliases"]));
            scope.named.push((name(&named["key"]), shape));
        }
        match node["type"].as_str() {
            Some("SELECT_NODE") => self.select(node, scope),
            Some("SET_OPERATION_NODE") => {
                let how = node["setop_type"].as_str().unwrap_or_default();
                let mut queries = list(&node["children"]).iter().map(|query| self.query(query, &scope));
                let first = queries.next().unwrap_or_default();
                if !how.starts_with("UNION") {
                    // The others only take rows away, by what's in both.
                    self.work(&first.clone().all());
                    queries.for_each(|other| self.work(&other.all()));
                    return first;
                }
                self.is_stacked.set(true);
                queries.fold(first, |first, next| first.over(next, how == "UNION_BY_NAME"))
            }
            Some("RECURSIVE_CTE_NODE") => {
                let first = self.query(&node["left"], &scope).renamed(&names(&node["aliases"]));
                let mut shape = first.clone();
                // Every round can take a value to another column. That's over when nothing new comes of it.
                for _ in 0..2 * (first.columns.len() + 1) {
                    scope.named.push((name(&node["cte_name"]), shape.clone()));
                    let next = first.clone().over(self.query(&node["right"], &scope), false);
                    scope.named.pop();
                    if next == shape {
                        break;
                    }
                    shape = next;
                }
                shape
            }
            _ => Shape::any(Made::default().any()),
        }
    }

    fn select(&self, node: &Json, mut scope: Scope) -> Shape {
        let sources = self.sources(&node["from_table"], &scope);
        scope.sources = sources;
        let mut shape = Shape::default();
        for item in list(&node["select_list"]) {
            if item["class"] == "STAR" {
                self.star(item, &scope, &mut shape);
                continue;
            }
            // A column on its own is only passed on.
            let made = if item["class"] == "COLUMN_REF" {
                Self::column(&names(&item["column_names"]), &scope)
            } else {
                self.expression(item, &scope)
            };
            if is_spread(item) {
                // Such as max(COLUMNS(*)), which makes a column out of each of them.
                shape.add(made);
                continue;
            }
            let own = match (name(&item["alias"]), item["class"].as_str()) {
                (alias, Some("COLUMN_REF")) if alias.is_empty() => names(&item["column_names"]).pop().unwrap_or_default(),
                (alias, _) => alias,
            };
            scope.given.push((own.clone(), made.clone()));
            shape.push(own, made);
        }
        // This can use the names that the columns have by now.
        self.join(self.pairs(&node["where_clause"], &scope));
        for part in ["group_expressions", "having", "qualify", "modifiers"] {
            self.inside(&node[part], &scope, Made::default());
        }
        shape.told_apart()
    }

    /// All columns, or all of those of one table, with whatever it leaves out or does with them.
    fn star(&self, star: &Json, scope: &Scope, shape: &mut Shape) {
        let own = name(&star["relation_name"]);
        let sources: Vec<&Source> = scope.sources.iter().filter(|source| own.is_empty() || source.called == own).collect();
        // COLUMNS('…') only takes some of them. And with something else in front, it takes everything out of a column.
        if !star["expr"].is_null() || (sources.is_empty() && !own.is_empty()) {
            return shape.add(scope.all());
        }
        // It can say which table a column is in.
        let is_it = |key: &Json, source: &Source, name: &str| match &key["column"] {
            Json::Null => self::name(key) == name,
            column => self::name(column) == name && ["", &source.called].contains(&self::name(&key["table"]).as_str()),
        };
        let is_out = |source: &Source, name: &str| {
            let mut out = ["exclude_list", "qualified_exclude_list"].iter().flat_map(|part| list(&star[part]));
            out.any(|key| is_it(key, source, name))
        };
        let named = |part: &str, source: &Source, name: &str| {
            list(&star[part]).iter().find(|item| is_it(&item["key"], source, name)).map(|item| item["value"].clone())
        };
        let both = |name: &String| {
            let those = scope.sources.iter().filter(|source| source.lent.contains(name) || source.shared.contains(name));
            those.filter_map(|source| source.shape.known(name).or_else(|| source.shape.other(name))).reduce(Made::or)
        };
        let is_plain = ["replace_list", "rename_list"].iter().all(|part| list(&star[part]).is_empty());
        for source in sources {
            for (name, made) in source.shape.columns.iter().filter(|(name, _)| !is_out(source, name)) {
                if own.is_empty() && source.shared.contains(name) {
                    continue;
                }
                let made = match named("replace_list", source, name) {
                    Some(value) => self.expression(&value, scope),
                    None if own.is_empty() && source.lent.contains(name) => both(name).unwrap_or_default(),
                    None => made.clone(),
                };
                let new = named("rename_list", source, name).map_or_else(|| name.clone(), |new| self::name(&new));
                shape.push(new, made);
            }
            if let Some(rest) = &source.shape.rest {
                if is_plain && shape.rest.is_none() && scope.sources.len() == 1 {
                    shape.rest = Some(rest.clone());
                } else {
                    shape.add(scope.all());
                }
            }
        }
    }

    fn sources(&self, from: &Json, scope: &Scope) -> Vec<Source> {
        let (alias, columns) = (name(&from["alias"]), names(&from["column_name_alias"]));
        let one = |called: &str, shape: Shape| vec![Source::new(if alias.is_empty() { called } else { &alias }, shape.renamed(&columns))];
        let known = || look(from).and_then(|look| self.tables.get(&look)).map(|table| table.shape());
        match from["type"].as_str() {
            None | Some("EMPTY") => Vec::new(),
            Some("JOIN") => self.both(from, scope),
            Some("SUBQUERY") => one("", self.query(&from["subquery"]["node"], scope)),
            Some("BASE_TABLE") => {
                let path = names(&from["qualified_name"]["path"]);
                let last = path.last().map(String::as_str).unwrap_or_default();
                let query = if path.len() == 1 { scope.query(last) } else { None };
                // DuckDB calls a file by its name, up to the first dot.
                let file = Path::new(last).file_name().and_then(|file| file.to_str()).filter(|_| query.is_none() && path.len() == 1);
                let called = file.and_then(|file| file.split('.').next()).unwrap_or(last);
                let mut table = one(called, query.or_else(known).unwrap_or_else(|| Shape::any(Made::default().any())));
                if let (true, Some((_, before))) = (alias.is_empty(), path.split_last()) {
                    table[0].path = before.to_vec();
                }
                table
            }
            Some("TABLE_FUNCTION") => {
                let made = || self.expression(&from["function"], scope).more();
                one(&name(&from["function"]["function_name"]), known().unwrap_or_else(|| Shape::any(made())))
            }
            Some("EXPRESSION_LIST") => {
                let row = |row: &Json| {
                    let made = list(row).iter().enumerate().map(|(i, item)| (format!("col{i}"), self.expression(item, scope)));
                    Shape { columns: made.collect(), rest: None }
                };
                let rows = list(&from["values"]).iter().map(row).reduce(|one, other| one.over(other, false));
                one("", rows.unwrap_or_default())
            }
            Some("PIVOT") => {
                // Some of its columns stay what they are, and it makes others out of the rest.
                let inside = Scope { above: Some(scope), sources: self.sources(&from["source"], scope), ..Scope::default() };
                let is_used = |name: &str| ["aggregates", "pivots"].iter().any(|part| says(&from[part], name));
                // With GROUP BY, only those stay.
                let is_left = |name: &str| list(&from["groups"]).is_empty() || says(&from["groups"], name);
                let columns = inside.sources.iter().flat_map(|source| source.shape.columns.clone());
                let columns = columns.filter(|(name, _)| !is_used(name) && is_left(name)).collect();
                one("", Shape { columns, rest: Some(Rest::Any(inside.all().any())) })
            }
            _ => one("", Shape::any(Made::default().any())),
        }
    }

    /// Two tables that it puts together.
    fn both(&self, from: &Json, scope: &Scope) -> Vec<Source> {
        // With LATERAL, what's on the right is about what's on the left.
        let mut both = Scope { above: Some(scope), sources: self.sources(&from["left"], scope), ..Scope::default() };
        let mut right = self.sources(&from["right"], &both);
        let find = |sources: &[Source], name: &str| {
            let found = |source: &Source| source.shape.known(name).or_else(|| source.shape.other(name));
            sources.iter().filter_map(found).reduce(Made::or)
        };
        let (mut shared, is_natural) = (names(&from["using_columns"]), from["ref_type"] == "NATURAL");
        if is_natural {
            let all = both.sources.iter().flat_map(|source| source.shape.columns.iter().map(|(name, _)| name.clone()));
            shared = all.filter(|name| right.iter().any(|source| source.shape.known(name).is_some())).collect();
        }
        // When it goes by what DuckDB calls a column without a name, nobody knows which one that is.
        let is_nameless = |source: &Source| source.shape.nameless().next().is_some();
        if shared.iter().any(|name| is_made_up(name)) || (is_natural && both.sources.iter().chain(&right).any(is_nameless)) {
            for source in both.sources.iter_mut().chain(&mut right) {
                source.shape = Shape::any(std::mem::take(&mut source.shape).all().any());
            }
        }
        // An ASOF JOIN looks for the closest one in the last of these, so that doesn't have to be the same.
        let equal = shared.len().saturating_sub(usize::from(from["ref_type"] == "ASOF"));
        let pair = |name: &String| find(&both.sources, name).zip(find(&right, name));
        let mut pairs: Vec<(Made, Made)> = shared[..equal].iter().filter_map(pair).collect();
        shared[equal..].iter().filter_map(pair).for_each(|(one, other)| self.work(&one.and(other)));
        right.iter_mut().for_each(|source| source.shared.extend(shared.iter().cloned()));
        both.sources.iter_mut().for_each(|source| source.lent.extend(shared.iter().cloned()));
        let left = both.sources.len();
        both.sources.append(&mut right);
        pairs.extend(self.pairs(&from["condition"], &both));
        self.join(pairs);
        // These only say which rows on the left it's about.
        if matches!(from["join_type"].as_str(), Some("SEMI" | "ANTI")) {
            both.sources.truncate(left);
        }
        both.sources
    }

    fn join(&self, pairs: Vec<(Made, Made)>) {
        let mut joins = self.joins.borrow_mut();
        if !pairs.is_empty() && !joins.contains(&pairs) {
            joins.push(pairs);
        }
    }

    /// It does something with these.
    fn work(&self, made: &Made) {
        self.works.borrow_mut().0.extend(made.from.0.iter().cloned());
    }

    /// What has to be the same for this to be true.
    fn pairs(&self, condition: &Json, scope: &Scope) -> Vec<(Made, Made)> {
        let is = |kinds: &[&str]| kinds.iter().any(|kind| condition["type"] == *kind);
        if is(&["CONJUNCTION_AND"]) {
            return list(&condition["children"]).iter().flat_map(|part| self.pairs(part, scope)).collect();
        }
        if !is(&["COMPARE_EQUAL", "COMPARE_NOT_DISTINCT_FROM"]) {
            self.expression(condition, scope);
            return Vec::new();
        }
        let [one, other] = ["left", "right"].map(|side| self.expression(&condition[side], scope));
        if one.from.is_empty() || other.from.is_empty() { Vec::new() } else { vec![(one, other)] }
    }

    fn expression(&self, item: &Json, scope: &Scope) -> Made {
        let function = name(&item["function_name"]);
        match item["class"].as_str() {
            Some("COLUMN_REF") => {
                let made = Self::column(&names(&item["column_names"]), scope);
                self.work(&made);
                made
            }
            Some("STAR") => {
                let mut shape = Shape::default();
                self.star(item, scope, &mut shape);
                let made = shape.all();
                self.work(&made);
                made
            }
            // By number, such as #1.
            Some("POSITIONAL_REFERENCE") => {
                let made = scope.all().any();
                self.work(&made);
                made
            }
            // Its names only mean something in there, as in lambda x: x + 1.
            Some("LAMBDA") if item["syntax_type"] == "LAMBDA_KEYWORD" => {
                let own = list(&item["lhs"]["arguments"]).iter().map(|part| &part["expression"]).chain([&item["lhs"]]);
                let own = own.filter_map(|part| names(&part["column_names"]).pop()).map(|name| (name, Made::default()));
                let sources = vec![Source::new("", Shape { columns: own.collect(), rest: None })];
                self.expression(&item["expr"], &Scope { above: Some(scope), sources, ..Scope::default() })
            }
            Some("CAST") => self.expression(&item["child"], scope).rewritten(),
            Some("FUNCTION") if REWRITES.contains(&function.as_str()) && list(&item["arguments"]).len() == 1 => {
                self.expression(&item["arguments"][0]["expression"], scope).rewritten()
            }
            Some("SUBQUERY") => {
                let shape = self.query(&item["subquery"]["node"], scope);
                // That's about whether there are any rows, and not about what's in them.
                if let Some("EXISTS" | "NOT_EXISTS") = item["subquery_type"].as_str() {
                    return shape.all().any();
                }
                self.work(&shape.clone().all());
                match item["subquery_type"].as_str() {
                    Some("SCALAR") => shape.columns.into_iter().next().map_or_else(|| Made::default().any(), |(_, made)| made),
                    _ => shape.all().and(self.expression(&item["child"], scope)),
                }
            }
            Some(class) => {
                let mut made = Made::default();
                made.uses.extend(Some(function).filter(|name| !name.is_empty() && item["is_operator"] != true));
                made.uses.extend((class == "WINDOW").then(|| "over".to_string()));
                item.as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(key, _)| *key != "type_expr")
                    .fold(made, |made, (_, part)| self.inside(part, scope, made))
            }
            None => Made::default(),
        }
    }

    /// Adds every expression in there.
    fn inside(&self, part: &Json, scope: &Scope, made: Made) -> Made {
        match part {
            Json::Object(item) if item.contains_key("class") => made.and(self.expression(part, scope)),
            Json::Object(item) => item.values().fold(made, |made, part| self.inside(part, scope, made)),
            Json::Array(list) => list.iter().fold(made, |made, part| self.inside(part, scope, made)),
            _ => made,
        }
    }

    fn column(names: &[String], scope: &Scope) -> Made {
        let mut next = Some(scope);
        while let Some(scope) = next {
            if let Some((made, used)) = scope.find(names) {
                return if used == names.len() { made } else { made.more() };
            }
            next = scope.above;
        }
        match names {
            [name] if FILLED_IN.contains(&name.as_str()) => Made::default(),
            // Such as "sum(a)", which is what DuckDB itself calls a column without a name.
            _ => Made::default().any(),
        }
    }
}

/// Whether DuckDB can have come up with this name itself, for a column without one. That's the SQL that it's made with, such as "sum(a)".
fn is_made_up(name: &str) -> bool {
    let is_word = name.chars().all(|c| c.is_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit());
    !is_word || ["null", "true", "false"].iter().any(|word| name.starts_with(word))
}

/// What tells a table in a FROM from others, whatever it's called there.
fn look(from: &Json) -> Option<String> {
    match from["type"].as_str()? {
        "BASE_TABLE" => match list(&from["qualified_name"]["path"]) {
            // That's a file, and most systems can have both a.csv and A.csv.
            [file] => file.as_str().map(str::to_string),
            path => Some(path.iter().map(name).collect::<Vec<_>>().join("\0")),
        },
        "TABLE_FUNCTION" => {
            let mut function = from["function"].clone();
            boil_down(&mut function);
            Some(function.to_string())
        }
        _ => None,
    }
}

/// Whether COLUMNS(…) is somewhere in there, so that it makes several columns.
fn is_spread(part: &Json) -> bool {
    match part {
        // What's in another query is only about that. And with a star in front, all of them go into the same column.
        Json::Object(item) if item.get("type").is_some_and(|kind| kind == "SUBQUERY" || kind == "OPERATOR_UNPACK") => false,
        Json::Object(item) => item.get("class").is_some_and(|class| class == "STAR") || item.values().any(is_spread),
        Json::Array(list) => list.iter().any(is_spread),
        _ => false,
    }
}

/// Whether this name is somewhere in there.
fn says(part: &Json, name: &str) -> bool {
    match part {
        Json::String(text) => text.to_lowercase() == name,
        Json::Object(item) => item.values().any(|part| says(part, name)),
        Json::Array(list) => list.iter().any(|part| says(part, name)),
        _ => false,
    }
}

fn list(part: &Json) -> &[Json] {
    part.as_array().map_or(&[], Vec::as_slice)
}

fn name(part: &Json) -> String {
    part.as_str().unwrap_or_default().to_lowercase()
}

fn names(part: &Json) -> Vec<String> {
    list(part).iter().map(name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(sql: &str) -> Recipe {
        let table = |id: &str, sql: &str, columns: &[&str]| {
            let columns = Some(columns.iter().map(|name| name.to_string()).collect());
            Table { id: id.into(), sql: sql.into(), columns }
        };
        let tables = [
            table("t", r#""w"."main"."t""#, &["id", "a", "b", "Code"]),
            table("u", r#""w"."main"."u""#, &["id", "t_id", "b", "name"]),
            table("f", "'raw/f.csv'", &["id", "x"]),
            table("g", "'raw/F.csv'", &["id"]),
        ];
        let sql = sql.replace("t!", "w.main.t").replace("u!", "w.main.u");
        Recipe::read(&Connection::open_in_memory().unwrap(), &[&sql], &tables)
    }

    fn shown(origins: &Origins) -> String {
        origins.0.iter().map(|(table, column)| format!("{table}.{column}")).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn knows_what_a_column_is_made_out_of() {
        for (sql, from, same, kept) in [
            // Only another name.
            ("select o.id as k from t! as o", "t.id", "t.id", "t.id"),
            ("select o.CODE \"K\" from t! as o", "t.code", "t.code", "t.code"),
            ("select f.x as k from 'raw/f.csv'", "f.x", "f.x", "f.x"),
            ("select id as k from 'raw/F.csv'", "g.id", "g.id", "g.id"),
            ("select t.a as k from t!", "t.a", "t.a", "t.a"),
            // The other table has a column with that name as well.
            ("select o.id as k, c.name from t! o left join u! c on c.t_id = o.id", "t.id", "t.id", "t.id"),
            ("select name as k from t! o join u! c using (id)", "u.name", "u.name", "u.name"),
            ("select id as k from t! o join u! c using (id)", "t.id u.id", "t.id u.id", "t.id u.id"),
            ("select k from (select * rename (id as k) from t! natural join u!)", "t.id u.id", "t.id u.id", "t.id u.id"),
            ("select id as k from t! semi join u! using (id)", "t.id", "t.id", "t.id"),
            ("select id as k from (select * from t!, u! join 'raw/f.csv' as f using (id))", "t.id", "t.id", "t.id"),
            ("select id_1 as k from (select * from t!, u! join 'raw/f.csv' as f using (id))", "f.id u.id", "f.id u.id", "f.id u.id"),
            ("select w.main.t.id as k from t! join other.main.t on w.main.t.id = other.main.t.id", "t.id", "t.id", "t.id"),
            ("select main.t.id as k from t! cross join (select b as t from u!) as main", "t.id", "t.id", "t.id"),
            ("with o as (select * from t!), c as (select id as cid from u!) select o.id as k from o, c", "t.id", "t.id", "t.id"),
            ("with s as (select o.b as id from t! as o) select s.id as k from s join u! on u.id = s.id", "t.b", "t.b", "t.b"),
            ("with s as (select id from t!), r as (select id from u!) select r.id as k from s, r", "u.id", "u.id", "u.id"),
            ("with s(k) as (select b from t!) select * from s", "t.b", "t.b", "t.b"),
            ("select x as k from (select b from t!) as s(x)", "t.b", "t.b", "t.b"),
            ("select id_1 as k from (select * from t!, u!)", "u.id", "u.id", "u.id"),
            ("select a as j, j as k from t!", "t.a", "t.a", "t.a"),
            ("select (select name from u! where u.t_id = t.id) as k from t!", "u.name", "u.name", "u.name"),
            ("select t.id as k, (select max(id) from u!) from t!", "t.id", "t.id", "t.id"),
            ("select k from (select * exclude (t.id) from t!, u!) s(x, y, z, k)", "u.id", "u.id", "u.id"),
            ("select k from (select * rename (u.id as k) from t!, u!)", "u.id", "u.id", "u.id"),
            // Written in another way.
            ("select cast(o.id as varchar) as k from t! as o", "t.id", "", "t.id"),
            ("select trim(lower(code)) as k from t!", "t.code", "", "t.code"),
            ("select id::decimal(10, 2) as k from t!", "t.id", "", "t.id"),
            ("select * replace (upper(k) as k) from (select code as k from t!)", "t.code", "", "t.code"),
            // More than that.
            ("select trim(a) || trim(b) as k from t!", "t.a t.b", "", ""),
            ("select trim(a, 'x') as k from t!", "t.a", "", ""),
            ("select case when a then b end as k from t!", "t.a t.b", "", ""),
            ("select lag(a) over (partition by b order by id) as k from t!", "t.a t.b t.id", "", ""),
            ("select list_transform(a, lambda id: id + 1) as k from t!", "t.a", "", ""),
            ("select list_reduce(a, lambda x, y: x + y + b) as k from t!", "t.a t.b", "", ""),
            ("select a -> '$.id' as k from t!", "t.a", "", ""),
            ("select a.b.c as k from t!", "t.a", "", ""),
            ("select o as k from 'raw/f.csv' as o", "f.id f.x", "", ""),
            ("select id in (select t_id from u!) as k from t!", "t.id u.t_id", "", ""),
            ("select md5(concat_ws('|', *columns(*))) as k from 'raw/f.csv'", "f.id f.x", "", ""),
            ("select md5(concat_ws('|', *columns(* exclude (id)))) as k from 'raw/f.csv'", "f.x", "", ""),
            ("select tag as k from t!, unnest(t.a) as s(tag)", "t.a", "", ""),
            // Nothing that's in a table.
            ("select null as k from t!", "", "", ""),
            ("select 1 as k from t!", "", "", ""),
            ("select current_date as k from t!", "", "", ""),
            ("select r.i as k from t!, range(3) r(i)", "", "", ""),
            ("select x as k from (values (1), (2)) v(x)", "", "", ""),
            // In a UNION, it's about where a column is in the list.
            ("select a as k from t! union all select b from u!", "t.a u.b", "t.a u.b", "t.a u.b"),
            ("select a as k from t! union all select upper(name) from u!", "t.a u.name", "", "t.a u.name"),
            ("select *, a as k from t! union all select *, name from u!", "t.a u.name", "t.a u.name", "t.a u.name"),
            ("select 'web' as k from t! union all select b as k from u!", "u.b", "", ""),
            ("select b as k, a from t! union all by name select id as a, name as k from u!", "t.b u.name", "t.b u.name", "t.b u.name"),
            ("select a as k from t! except select b from u!", "t.a", "t.a", "t.a"),
            ("with recursive r(n) as (select id from t! union all select n + 1 from r) select n as k from r", "t.id", "", ""),
            (
                "with recursive r(x, y, z) as (select id, a, b from t! union all select y, z, x from r) select x as k from r",
                "t.a t.b t.id",
                "t.a t.b t.id",
                "t.a t.b t.id",
            ),
            // It can be any of these.
            ("select k from t! pivot (sum(b) for code in ('x' as k))", "t.a t.b t.code t.id ?", "", ""),
            ("select code as k from t! pivot (sum(b) for code in ('x' as code))", "t.a t.b t.code t.id ?", "", ""),
            ("select a as k from t! pivot (sum(b) as a for code in ('x' as a) group by id)", "t.a t.b t.code t.id ?", "", ""),
            ("select id as k from t! pivot (sum(b) for code in ('x') group by id)", "t.id", "t.id", "t.id"),
            ("select k from (select max(columns(*)) from 'raw/f.csv')", "f.id f.x ?", "", ""),
            ("select k from (select max(columns(*)), 1 from 'raw/f.csv') s(k)", "f.id f.x ?", "", ""),
            ("select k from (select * like 'x%' from 'raw/f.csv') s(k)", "f.id f.x ?", "", ""),
            ("select #1 as k from 'raw/f.csv'", "f.id f.x ?", "", ""),
            // The first one can already have the name of the second.
            ("select x as k from (select columns('^x$'), id as x from 'raw/f.csv')", "f.id f.x ?", "", ""),
            (
                "select id as k from (select * from t! full join (select columns('^id$') from 'raw/f.csv') q using (id))",
                "f.id f.x t.id ?",
                "",
                "",
            ),
            // DuckDB calls the first one "sum(a)" too.
            ("select \"sum(a)\" as k from (select sum(a) from t! union all by name select b as \"sum(a)\" from u!)", "t.a u.b ?", "", ""),
            ("select kind as k from t! unpivot (val for kind in (a, b))", "t.a t.b t.code t.id ?", "", ""),
            (
                "select k from (select (select name from u!) || max(columns(*)), min(columns('x')) from 'raw/f.csv')",
                "f.id f.x u.name ?",
                "",
                "",
            ),
            ("select exists (select name from u! where u.t_id = t.id) as k from t!", "u.name ?", "", ""),
            ("select \"sum(a)\" as k from (select sum(a) from t!)", "t.a ?", "", ""),
            ("select \"sum(a)\" as k from (select sum(a), sum(b) as \"sum(a)\" from t!)", "t.a t.b ?", "", ""),
            (
                "select \"sum(a)\" as k from (select * from (select id as \"sum(a)\" from u!) l full join (select sum(a) from t!) r using (\"sum(a)\"))",
                "t.a u.id ?",
                "",
                "",
            ),
            (
                "select \"sum(a)\" as k from (select b as \"sum(a)\" from u!) l full join (select sum(a) from t!) r using (\"sum(a)\")",
                "t.a u.b ?",
                "",
                "",
            ),
            // The one without a name is only in there once, so the next one can be another one.
            (
                "select k from (select * from (select b as \"sum(a)\" from u!) l join (select sum(a), id, code from t! group by all) r using (\"sum(a)\")) s(x, y, k)",
                "t.a t.code t.id u.b ?",
                "",
                "",
            ),
            // So nobody knows whether these are three columns or four.
            (
                "select r as k from (select 0 as \"sum(a)\" union all by name select sum(a), 0 as y, sum(b) as z from t!) s(p, q, r)",
                "t.a t.b ?",
                "",
                "",
            ),
            ("pivot t! on a using sum(b)", "f.id f.x g.id t.a t.b t.code t.id u.b u.id u.name u.t_id ?", "", ""),
            ("select x as k from somewhere_else", " ?", "", ""),
            ("select 1 as j from t!", " ?", "", ""),
        ] {
            let recipe = read(sql);
            let made = recipe.made("K");
            let all = shown(&made.from) + if made.is_open { " ?" } else { "" };
            assert_eq!((all.as_str(), shown(&made.same).as_str(), shown(&made.kept).as_str()), (from, same, kept), "{sql}");
        }
        assert!(read("select lag(a) over () as k from t!").made("k").uses.iter().eq(["lag", "over"]));
        assert!(read("select a from t! union select b from u!").is_stacked && !read("select 'union' as a from t! -- union").is_stacked);
    }

    #[test]
    fn a_later_run_can_do_something_else() {
        let tables = [Table { id: "t".into(), sql: "t".into(), columns: Some(vec!["a".into(), "b".into()]) }];
        let conn = Connection::open_in_memory().unwrap();
        let recipe = Recipe::read(&conn, &["select a as k, a as j from t", "select b as k, a as j from t"], &tables);
        assert_eq!((shown(&recipe.made("k").same), shown(&recipe.made("j").same)), ("t.a t.b".into(), "t.a".into()));
        // Nobody knows what's in this one, but it's still clear which column this is.
        let tables = [Table { columns: None, ..tables.into_iter().next().unwrap() }];
        let recipe = Recipe::read(&conn, &["select o.a as k, b as j from t as o"], &tables);
        assert_eq!((shown(&recipe.made("k").same), shown(&recipe.made("j").same)), ("t.a".into(), "t.b".into()));
        let first = "select a as k from t! where a <> 'x'".replace("t!", "w.main.t");
        let known = [Table { columns: Some(vec!["a".into(), "b".into()]), sql: r#""w"."main"."t""#.into(), id: "t".into() }];
        let recipe = Recipe::read(&conn, &[&first, "select max(columns(*)) from w.main.t"], &known);
        assert_eq!((shown(&recipe.made("k").from).as_str(), recipe.made("k").is_open), ("t.a t.b", true));
        for sql in [
            "select k from t as o(k)",
            "select k from (select * rename (a as k) from t)",
            "select s.k from (select *, a as k from t) s(x)",
            "select k from (select *, a as k from t)",
            "with recursive r as (select * from t union all select o.a, o.b from t as o join r on o.a = r.k) select k from r",
        ] {
            assert!(Recipe::read(&conn, &[sql], &tables).made("k").is_open, "{sql}");
        }
        // What comes back in a later round can be about a column that it doesn't know.
        let known_too = Table { columns: Some(vec!["id".into(), "b".into()]), sql: "u".into(), id: "u".into() };
        let tables = [tables.into_iter().next().unwrap(), known_too];
        let sql = "with recursive r as (select * from t union all select u.b from r join u on r.x = u.id) select 1 as k from r";
        assert!(Recipe::read(&conn, &[sql], &tables).reads("u", "b"));
        // One of them gives it a name, and in the other one DuckDB does that.
        let recipe = Recipe::read(&conn, &["select max(a) from w.main.t", "select b as \"max(a)\" from w.main.t"], &known);
        assert_eq!((shown(&recipe.made("max(a)").from).as_str(), recipe.made("max(a)").is_open), ("t.a t.b", true));
    }

    #[test]
    fn knows_what_has_to_be_the_same() {
        let found = |sql: &str| {
            let pair = |(one, other): &(Made, Made)| format!("{} = {}", shown(&one.from), shown(&other.from));
            read(sql).joins.iter().map(|pairs| pairs.iter().map(pair).collect::<Vec<_>>().join(", ")).collect::<Vec<_>>()
        };
        for (sql, joins) in [
            (
                "select 1 from t! o left join u! c on o.Id = c.t_id and c.b = 0 and upper(o.code) = c.name",
                &["t.id = u.t_id, t.code = u.name"][..],
            ),
            ("select 1 from t! natural join u!", &["t.id = u.id, t.b = u.b"]),
            ("select 1 from t! o join u! c using (id) join u! d on o.a = d.id", &["t.id = u.id", "t.a = u.id"]),
            ("select 1 from t!, u! where t.id = u.t_id and (t.a = u.b or t.a = 1) and t.b > u.b", &["t.id = u.t_id"]),
            ("with o as (select id as i from t!), c as (select t_id as j from u!) select 1 from o join c on i = j", &["t.id = u.t_id"]),
            ("select t.id as i, u.t_id as j from t!, u! where i = j", &["t.id = u.t_id"]),
            ("select 1 from t! asof join u! using (b, id)", &["t.b = u.b"]),
            ("select 1 from t! where exists (select 1 from u! where u.t_id = t.id)", &["u.t_id = t.id"]),
            ("select 1 from t!, lateral (select 1 from u! where u.t_id = t.id)", &["u.t_id = t.id"]),
            ("select 'on t.id = u.id' from t! cross join u! -- on t.id = u.id", &[]),
        ] {
            assert_eq!(found(sql), joins, "{sql}");
        }
        assert_eq!(shown(&read("select a from t! where code::int > 1 order by b").works), "t.b t.code");
        assert_eq!(shown(&read("with o as (select a, b from t!) select b, a::int as a from o").works), "t.a");
        assert_eq!(shown(&read("select * from t!").works), "");
        assert_eq!(shown(&read("select a from t! except select b from u!").works), "t.a u.b");
        assert_eq!(shown(&read("select a from t! where id in (select t_id from u!)").works), "t.id u.t_id");
        assert_eq!(shown(&read("select x from 'raw/f.csv' order by #1").works), "f.id f.x");
        assert_eq!(shown(&read("select a from t! asof join u! using (b, id)").works), "t.id u.id");
        let sql = "select l.id from (select id, a as \"max(b)\" from t!) l asof join (select max(b) from u!) r using (\"max(b)\")";
        assert_eq!(shown(&read(sql).works), "t.a t.id u.b");
        let some = read("with o as (select a, b from t!) select a from o join u! using (b)");
        assert!(["a", "b"].iter().all(|name| some.reads("t", name)) && !some.reads("t", "id"), "{some:?}");
    }

    #[test]
    fn knows_which_names_duckdb_comes_up_with() {
        let conn = Connection::open_in_memory().unwrap();
        for made in [
            "1",
            "-1.5",
            "'x'",
            "null",
            "true",
            "count(*)",
            "sum(a) over ()",
            "a + 1",
            "a::int",
            "not b",
            "a is null",
            "[a]",
            "{'a': a}",
            "l[1]",
            "date '2026-01-01'",
            "interval 1 day",
            "case when b then 1 end",
            "(select 1)",
            "exists (select 1)",
            "a in (1, 2)",
            "row(1, 2)",
            "lower('x')",
            "now()",
            "coalesce(a, 1)",
            "a between 1 and 2",
            "'x' like 'y'",
            "s['a']",
            "struct_extract(s, 'a')",
        ] {
            let sql =
                format!("select column_name from (describe select {made} from (select 1 as a, true as b, {{'a': 1}} as s, [1] as l))");
            let name: String = conn.query_row(&sql, [], |row| row.get(0)).unwrap();
            assert!(is_made_up(&name.to_lowercase()), "{made} is called {name}");
        }
        assert!(!["id", "order_id", "id_1", "größe", "_x", "count"].iter().any(|name| is_made_up(name)));
    }

    /// DuckDB goes on for a thousand of these.
    #[test]
    fn copes_with_a_query_that_goes_very_deep() {
        let sql = format!("select a{} as k from t!", " || a".repeat(990));
        let deep = crate::release::with_room(|| Ok(shown(&read(&sql).made("k").from))).unwrap();
        assert!(deep == "t.a" || deep.contains("u.name"), "{deep}");
    }
}
