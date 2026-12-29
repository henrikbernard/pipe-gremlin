//! Production: what's in it, and the only code that changes it.
//!
//! Everything changes in one transaction, and only while production still is what it was when the
//! release was made. Nothing but the warehouse may open the file of a production database: closing it
//! would also take away the lock that DuckDB has on it.

pub mod postgres;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, anyhow, bail};
use duckdb::{Connection, OptionalExt, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};

use crate::{
    floor::Shift,
    jinja::{Relation, quote_ident, quote_text},
    project::{DRAFT, JOURNAL, Profile, RELEASE, SAVED, leads_to},
    warehouse::{
        Column, Lease, OLD_FORMAT, Patience, Warehouse, columns, holder, in_transaction, stand_in, standing_in, table, table_type,
        tidy_error,
    },
};

/// How many releases can be undone.
const KEPT: usize = 3;
/// What has to be left on a disk after everything is written.
const SPARE: u64 = 64 << 20;
/// The format of this version of DuckDB.
const NEWEST: &str = "latest";

/// Where something is in a database. To DuckDB, only the letters from A to Z are the same in capitals.
pub type Place = (String, String);

pub fn place(schema: &str, name: &str) -> Place {
    (schema.to_ascii_lowercase(), name.to_ascii_lowercase())
}

fn place_of(relation: &Relation) -> Place {
    place(&relation.schema, &relation.name)
}

/// What people call a table. With a dot inside one of its names, it would look like another table.
pub fn title(relation: &Relation) -> String {
    let part = |name: &str| if name.contains(['.', '"']) { quote_ident(name) } else { name.into() };
    format!("{}.{}", part(&relation.schema), part(&relation.name))
}

/// What a table or view is, down to every value in it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Shape {
    pub view: bool,
    /// Its definition, as DuckDB writes it down.
    pub sql: String,
    /// Stands for what a view asks for, without the name of its own database. DuckDB can write that down in
    /// another way once it has read it back from the file, so this is always from after that.
    pub query: String,
    /// The statements that make its indexes and comments.
    pub extras: Vec<String>,
    pub columns: Vec<Column>,
    /// Columns that DuckDB works out by itself.
    pub generated: Vec<String>,
    pub rows: u64,
    /// Stands for all values, whatever the order of the rows.
    pub values: String,
    /// Also notices when the same rows are in another order.
    pub order: String,
    /// A view that only gives an error.
    pub broken: bool,
}

impl Shape {
    /// Another version of DuckDB can write down a definition or count up the values in another way.
    /// Then this isn't exact, and only looks at what doesn't depend on that.
    pub fn same(&self, other: &Self, exact: bool) -> bool {
        let definition = |shape: &Self| (if shape.view { &shape.query } else { &shape.sql }.clone(), shape.extras.clone());
        if self.view != other.view || (exact && definition(self) != definition(other)) {
            return false;
        }
        // DuckDB looks up the columns of a view again whenever someone reads it.
        let table = self.columns == other.columns && self.rows == other.rows;
        self.view || (table && (!exact || (&self.values, &self.order) == (&other.values, &other.order)))
    }

    /// The same rows, but not in the same order.
    pub fn shuffled(&self, other: &Self) -> bool {
        !self.same(other, true) && self.same(&Self { order: self.order.clone(), ..other.clone() }, true)
    }
}

pub type Catalog = BTreeMap<Place, (Relation, Shape)>;

/// Every table and view in a database, without looking at the rows.
pub fn catalog(conn: &Connection, database: &str) -> Result<Catalog> {
    let read = |what: &str, function: &str, rest: &str, width| {
        let sql = format!("SELECT {what} FROM {function}() WHERE lower(database_name) = lower({}) {rest}", quote_text(database));
        table(conn, &sql, width)
    };
    let text = |cell: &Option<String>| cell.clone().unwrap_or_default();
    let mut all = Catalog::new();
    for (view, name, function) in [(false, "table_name", "duckdb_tables"), (true, "view_name", "duckdb_views")] {
        for row in read(&format!("schema_name, {name}, sql, comment"), function, "AND NOT internal AND NOT temporary", 4)? {
            let relation = Relation::table(database, &text(&row[0]), &text(&row[1]));
            let mut shape = Shape { view, sql: text(&row[2]), ..Shape::default() };
            if let Some(comment) = &row[3] {
                let kind = if view { "VIEW" } else { "TABLE" };
                shape.extras.push(format!("COMMENT ON {kind} {} IS {}", inside(&relation), quote_text(comment)));
            }
            all.insert(place_of(&relation), (relation, shape));
        }
    }
    let found = "schema_name, table_name, column_name, data_type, comment, is_generated::VARCHAR";
    for row in read(found, "duckdb_columns", "ORDER BY table_oid, column_index", 6)? {
        let Some((relation, shape)) = all.get_mut(&place(&text(&row[0]), &text(&row[1]))) else { continue };
        let name = text(&row[2]);
        if let Some(comment) = &row[4] {
            shape.extras.push(format!("COMMENT ON COLUMN {}.{} IS {}", inside(relation), quote_ident(&name), quote_text(comment)));
        }
        if row[5].as_deref() == Some("true") {
            shape.generated.push(name.clone());
        }
        shape.columns.push(Column { name, kind: text(&row[3]) });
    }
    for row in read("schema_name, table_name, index_name, sql, comment", "duckdb_indexes", "AND sql IS NOT NULL ORDER BY index_name", 5)? {
        let Some((relation, shape)) = all.get_mut(&place(&text(&row[0]), &text(&row[1]))) else { continue };
        shape.extras.push(text(&row[3]));
        if let Some(comment) = &row[4] {
            let index = format!("{}.{}", quote_ident(&relation.schema), quote_ident(&text(&row[2])));
            shape.extras.push(format!("COMMENT ON INDEX {index} IS {}", quote_text(comment)));
        }
    }
    Ok(all)
}

/// The name of a table inside its own database.
fn inside(relation: &Relation) -> String {
    format!("{}.{}", quote_ident(&relation.schema), quote_ident(&relation.name))
}

/// Looks at the rows as well.
pub fn weigh(conn: &Connection, relation: &Relation, shape: &mut Shape) -> Result<()> {
    if shape.view {
        shape.broken = columns(conn, &relation.sql).is_err();
        shape.query = question(conn, &[&relation.database], &shape.sql, false);
        return Ok(());
    }
    // Every column goes into one number for the row, whatever the columns are called.
    let sql = format!(
        "SELECT count(*)::VARCHAR, coalesce(sum(h), 0)::VARCHAR, coalesce(sum(hash(h, n)), 0)::VARCHAR
         FROM (SELECT hash(*COLUMNS(*)) AS h, row_number() OVER () AS n FROM {})",
        relation.sql
    );
    let row = table(conn, &sql, 3)?.pop().unwrap_or_default();
    let [Some(rows), Some(values), Some(order)] = &row[..] else { bail!("DuckDB couldn't count {}", title(relation)) };
    (shape.rows, shape.values, shape.order) = (rows.parse()?, values.clone(), order.clone());
    Ok(())
}

/// The full shapes of these tables and views, as far as they exist.
pub fn shapes<'a>(conn: &Connection, database: &str, places: impl IntoIterator<Item = &'a Place>) -> Result<BTreeMap<Place, Shape>> {
    let mut all = catalog(conn, database)?;
    let mut found: Vec<_> = places.into_iter().filter_map(|place| Some((place.clone(), all.remove(place)?))).collect();
    // In a transaction, nothing works any more after a view that gives an error. So views come last.
    found.sort_by_key(|(_, (_, shape))| shape.view);
    let weighed = found.into_iter().map(|(place, (relation, mut shape))| {
        weigh(conn, &relation, &mut shape)?;
        Ok((place, shape))
    });
    weighed.collect()
}

/// Makes an exact copy of a table: rows, order, keys, indexes and comments.
pub fn copy(conn: &Connection, shape: &Shape, from: &Relation, to: &Relation) -> Result<()> {
    standing_in(conn, &to.database, || in_transaction(conn, || lay(conn, shape, from, to)))
}

/// The same for whoever already stands in the other database, in the middle of a transaction.
fn lay(conn: &Connection, shape: &Shape, from: &Relation, to: &Relation) -> Result<()> {
    let filled = shape.columns.iter().filter(|column| !shape.generated.contains(&column.name));
    let filled = filled.map(|column| quote_ident(&column.name)).collect::<Vec<_>>().join(", ");
    let work = || {
        conn.execute_batch(&format!("CREATE SCHEMA IF NOT EXISTS {}.{}", quote_ident(&to.database), quote_ident(&to.schema)))?;
        conn.execute_batch(&shape.sql)?;
        conn.execute_batch(&format!("INSERT INTO {} ({filled}) SELECT {filled} FROM {}", to.sql, from.sql))?;
        shape.extras.iter().try_for_each(|extra| conn.execute_batch(extra))
    };
    work().map_err(tidy_error).with_context(|| format!("Gremlin can't make an exact copy of {}", title(from)))
}

/// Whether two tables with the same rows are also in the same order, as far as the query behind them asks
/// for one. Rows that sort the same can come back in another order every time, and that means nothing.
/// Gives an error when it's impossible to tell.
pub fn same_order(conn: &Connection, sql: &str, shape: &Shape, one: &Relation, other: &Relation) -> Result<bool> {
    let orders = |node: &Json| -> Vec<Json> {
        let orders = node["modifiers"].as_array().into_iter().flatten().filter(|modifier| modifier["type"] == "ORDER_MODIFIER");
        orders.flat_map(|modifier| modifier["orders"].as_array()).flatten().map(|order| order["expression"].clone()).collect()
    };
    let mut query = parse(conn, sql)?;
    let mut keys = orders(&query["statements"][0]["node"]);
    query["statements"][0]["node"]["modifiers"] = json!([]);
    let mut deeper = false;
    visit(&mut query, &mut |node| deeper |= node.contains_key("modifiers") && !orders(&json!(node)).is_empty());
    if deeper {
        bail!("Rows can still have the order of something inside the query");
    }
    if keys.is_empty() {
        return Ok(true);
    }

    let names = shape.columns.iter().map(|column| quote_ident(&column.name)).collect::<Vec<_>>().join(", ");
    let mut question = parse(conn, &format!("SELECT {names} FROM gremlin_rows"))?;
    let made = question["statements"][0]["node"]["select_list"].take();
    for key in &mut keys {
        match key["class"].as_str() {
            // "ORDER BY 2" is about the second column that the query makes.
            Some("CONSTANT") => {
                let place: usize = key["literal"]["text"].as_str().unwrap_or_default().parse()?;
                *key = made.get(place.wrapping_sub(1)).context("There is no such column")?.clone();
            }
            // And this is "ORDER BY ALL".
            Some("STAR") if key["expr"].is_null() => {}
            Some("COLUMN_REF") if key["column_names"].as_array().is_some_and(|names| names.len() == 1) => {}
            // Anything else is about what the query reads, and that isn't here. Only a name that isn't in
            // there has to be about what it makes.
            _ => {
                let mut everything = query.clone();
                let node = &mut everything["statements"][0]["node"];
                node["select_list"] = parse(conn, "SELECT * FROM t")?["statements"][0]["node"]["select_list"].take();
                ["where_clause", "having", "qualify", "sample"].iter().for_each(|part| node[part] = Json::Null);
                ["group_expressions", "group_sets"].iter().for_each(|part| node[part] = json!([]));
                node["aggregate_handling"] = "STANDARD_HANDLING".into();
                let read = columns(conn, &format!("({})", unparse(conn, &everything)?))?;
                let mut found = Vec::new();
                visit(key, &mut |node| found.extend(node.get("column_names").and_then(Json::as_array).cloned()));
                let known = |name: &Json| read.iter().any(|column| name.as_str().is_some_and(|n| n.eq_ignore_ascii_case(&column.name)));
                if found.is_empty() || found.iter().any(|names| names.len() > 1 || known(&names[0])) {
                    bail!("The query sorts by something that isn't in the table");
                }
            }
        }
    }
    question["statements"][0]["node"]["select_list"] = keys.into();
    let keys = unparse(conn, &question)?;
    let order_of = |relation: &Relation| -> Result<String> {
        let sql = format!(
            "WITH gremlin_rows AS (FROM {}) SELECT coalesce(sum(hash(h, n)), 0)::VARCHAR
             FROM (SELECT hash(*COLUMNS(*)) AS h, row_number() OVER () AS n FROM ({keys}))",
            relation.sql
        );
        Ok(conn.query_row(&sql, [], |row| row.get(0))?)
    };
    Ok(order_of(one)? == order_of(other)?)
}

/// Stands for what a view asks for, without the name of its own database. That can be in front of every other
/// name, but DuckDB mostly leaves it out when it writes down a view. In a rehearsal, that database has two names.
///
/// `new` is for a view that isn't there yet: then nothing has been left out so far.
///
/// None of this may give an error in DuckDB: that would end the transaction that someone needs this for.
fn question(conn: &Connection, databases: &[&str], sql: &str, new: bool) -> String {
    let (names, query) = parts_of(sql);
    let tree = parse(conn, query).and_then(|mut tree| {
        if new {
            shorten(&mut tree, databases, &BTreeSet::new(), &mut |_| true);
        }
        peel(conn, &mut tree)?;
        let tables = tables_in(&mut tree);
        let own = |name: &Json| databases.iter().any(|own| is_name(name, own));
        visit(&mut tree, &mut |node| {
            if let Some(names) = node.get_mut("path").and_then(Json::as_array_mut)
                && (2..=3).contains(&names.len())
                && own(&names[0])
            {
                names.remove(0);
            }
            if let Some(names) = node.get_mut("column_names").and_then(Json::as_array_mut)
                && has_database(names, &tables)
                && own(&names[0])
            {
                names.remove(0);
            }
            // Behind EXCLUDE and RENAME, DuckDB leaves it where it is.
            if node.contains_key("column") && node.get("catalog").is_some_and(own) {
                node.remove("catalog");
            }
        });
        // Before version 2, DuckDB also wrote down where its own functions are.
        visit(&mut tree, &mut |node| {
            let function = node.get("type").is_some_and(|kind| kind == "FUNCTION");
            if let Some(names) = node.get_mut("qualified_name").filter(|_| function).and_then(|name| name["path"].as_array_mut())
                && names.len() == 2
                && names[0] == "main"
            {
                names.remove(0);
            }
        });
        boil_down(&mut tree);
        Ok(tree.to_string())
    });
    // If DuckDB can't read it, the text has to do. Every other part between quotes is a value.
    let without = |text: &str| databases.iter().fold(text.to_string(), |text, own| text.replace(&format!("{own}."), ""));
    let bare = |(i, text): (usize, &str)| if i % 2 == 0 { without(text) } else { text.into() };
    let text = tree.unwrap_or_else(|_| query.split('\'').enumerate().map(bare).collect::<Vec<_>>().join("'"));
    hex(&Sha256::digest(format!("{names}\n{text}")))
}

fn is_name(name: &Json, other: &str) -> bool {
    name.as_str().is_some_and(|name| name.eq_ignore_ascii_case(other))
}

/// Whether the name of a column starts with the full name of a table that the query reads. Otherwise, "live.a.b" is
/// about something else that happens to be called "live".
fn has_database(names: &[Json], tables: &[Vec<String>]) -> bool {
    let is_table = |table: &Vec<String>| table.iter().rev().zip(names[..3].iter().rev()).all(|(part, name)| is_name(name, part));
    names.len() > 2 && tables.iter().any(is_table)
}

/// Leaves out the name of the database in front of a column, the way DuckDB does when it writes down a view, but
/// only where `which` says so. "live.a.abs()" is about a column too, unless this is one of the `functions`.
fn shorten(tree: &mut Json, databases: &[&str], functions: &BTreeSet<Place>, which: &mut dyn FnMut(&[Json]) -> bool) {
    let known = |names: &[Json]| match names {
        [_, schema, name] => functions.contains(&place(schema.as_str().unwrap_or_default(), name.as_str().unwrap_or_default())),
        _ => false,
    };
    visit(tree, &mut |node| {
        let function = node.get("type").is_some_and(|kind| kind == "FUNCTION");
        let names = if function { node.get_mut("qualified_name").map(|name| &mut name["path"]) } else { node.get_mut("column_names") };
        let Some(names) = names.and_then(Json::as_array_mut) else { return };
        let own = names.len() > 2 && databases.iter().any(|own| is_name(&names[0], own));
        if own && !(function && known(names)) && which(names) {
            names.remove(0);
        }
    });
}

/// What's wrong when DuckDB makes another view of this in production than in the rehearsal. It leaves out the name
/// of the view's own database in front of other names, without looking at what that stands for: "live.a.b" becomes
/// "a.b", also when "live" is a column. So this asks DuckDB what it would do for both, once the rehearsal has
/// everything that the view reads. `functions` are those in production.
pub fn misread(conn: &Connection, sql: &str, database: &str, functions: &BTreeSet<Place>) -> Option<String> {
    let mut tree = parse(conn, sql).ok()?;
    // It already did the same with the name of the rehearsal.
    shorten(&mut tree, &[RELEASE], &BTreeSet::new(), &mut |_| true);
    let planned = |which: &mut dyn FnMut(&[Json]) -> bool| {
        let mut tree = tree.clone();
        shorten(&mut tree, &[database], functions, which);
        plan(conn, &unparse(conn, &tree)?)
    };
    let mut names = Vec::new();
    shorten(&mut tree.clone(), &[database], functions, &mut |name| {
        names.push(name.to_vec());
        false
    });
    let first = names.first()?;
    let wrong = standing_in(conn, RELEASE, || {
        let good = planned(&mut |_| false)?;
        let same = |which: &mut dyn FnMut(&[Json]) -> bool| planned(which).is_ok_and(|plan| plan == good);
        let alone = |name: &&Vec<Json>| !same(&mut |other| other == name.as_slice());
        Ok(if same(&mut |_| true) { None } else { Some(names.iter().find(alone).unwrap_or(first)) })
    });
    let said = wrong.unwrap_or(Some(first))?[1..].iter().filter_map(Json::as_str).collect::<Vec<_>>().join(".");
    Some(format!("{} Use a name there that doesn't start with {database}.", lost(&said, database)))
}

fn lost(rest: &str, database: &str) -> String {
    format!(
        "says {database}.{rest}. When DuckDB writes down a view, it leaves out {database}, the name of its database, and then that can be about something else."
    )
}

/// What's wrong with the names in a view of a rehearsal, as far as that's clear before there's anything it can
/// read. `databases` has the names of all of them, and `database` is the one of production.
pub fn unclear(conn: &Connection, sql: &str, database: &str, databases: &[&str]) -> Option<String> {
    let is = |name: &str, other: &str| name.eq_ignore_ascii_case(other);
    let mut why = None;
    visit(&mut parse(conn, sql).ok()?, &mut |node| {
        let names: Vec<&str> = node.get("path").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str).collect();
        match names[..] {
            // A WITH can have that name too, or a table in the schema of the view.
            [first, name] if is(first, database) => why = Some(format!("{} Make it {database}.main.{name}.", lost(name, database))),
            [first, schema, _] if (is(first, database) || is(first, RELEASE)) && databases.iter().any(|other| is(schema, other)) => {
                why = Some(format!(
                    "reads from the schema {schema}, but there's a database with that name too. DuckDB can't make a view like that, so one of them needs another name."
                ));
            }
            _ => {}
        }
    });
    why
}

/// What's wrong with a query that has a column without a name of its own. DuckDB calls it after its text. With the
/// name of this database in there, production would get another one. That can also end up in its rows, for example
/// with to_json().
pub fn nameless(conn: &Connection, sql: &str, database: &str) -> Option<String> {
    // Nobody ever sees what these are called.
    const UNSEEN: &str = "unseen";
    let hide = |query: Option<&mut Json>| {
        if let Some(query) = query.and_then(Json::as_object_mut) {
            query.insert(UNSEEN.into(), true.into());
        }
    };
    let full = |column: &Json| {
        let mut found = false;
        visit(&mut column.clone(), &mut |node| {
            let starts = |key: &str, least: usize| {
                let names = node.get(key).and_then(Json::as_array);
                names.is_some_and(|names| names.len() >= least && is_name(&names[0], database))
            };
            found |= starts("path", 2) || starts("column_names", 3);
        });
        found
    };
    let named =
        |column: &Json| column.get(UNSEEN).is_some() || column["alias"] != "" || column["type"] == "COLUMN_REF" || column["type"] == "STAR";
    // A star can be any number of columns, and so can a struct that's taken apart.
    let single = |column: &Json| {
        let mut one = true;
        visit(&mut column.clone(), &mut |node| {
            let is = |key: &str, words: &[&str]| node.get(key).is_some_and(|it| words.iter().any(|word| is_name(it, word)));
            one &= !is("type", &["STAR"]) && !is("function_name", &["unnest", "unlist"]);
        });
        one
    };
    let mut found = None;
    visit(&mut parse(conn, sql).ok()?, &mut |node| {
        let unseen = node.contains_key(UNSEEN);
        let is = |key: &str, word: &str| node.get(key).and_then(Json::as_str).is_some_and(|text| text.contains(word));
        // Only the first query in a UNION gives its columns a name, unless those have to match.
        let (union, by_name, again) = (is("type", "SET_OPERATION"), is("setop_type", "BY_NAME"), is("type", "RECURSIVE_CTE"));
        if union && !by_name {
            let queries = node.get_mut("children").and_then(Json::as_array_mut).into_iter().flatten();
            queries.skip(usize::from(!unseen)).for_each(|query| hide(Some(query)));
        }
        if again {
            hide(node.get_mut("right"));
        }
        if node.contains_key("subquery_type") {
            hide(node.get_mut("subquery").and_then(|query| query.get_mut("node")));
        }
        // A list of names after a subquery or a WITH goes before what the columns in there are called.
        for (names, query, columns) in [("column_name_alias", "subquery", "/node/select_list"), ("aliases", "query_node", "/select_list")] {
            let names = node.get(names).and_then(Json::as_array).map_or(0, Vec::len);
            let columns = node.get_mut(query).and_then(|query| query.pointer_mut(columns)).and_then(Json::as_array_mut);
            columns.into_iter().flatten().take(names).take_while(|column| single(column)).for_each(|column| hide(Some(column)));
        }
        let mut columns = node.get("select_list").and_then(Json::as_array).filter(|_| !unseen).into_iter().flatten();
        if let Some(column) = columns.find(|column| !named(column) && full(column)) {
            found.get_or_insert_with(|| column.clone());
        }
    });
    let mut query = parse(conn, "SELECT 1").ok()?;
    query["statements"][0]["node"]["select_list"] = json!([found?]);
    let text = unparse(conn, &query).ok()?;
    Some(format!(
        "has a column without a name of its own, so DuckDB calls it {}. That depends on the name of its database, and in a rehearsal that's another one. Give it a name with AS.",
        text.trim_start_matches("SELECT ").trim_end_matches(';')
    ))
}

/// The functions that someone made in a database.
pub fn functions(conn: &Connection, database: &str) -> Result<BTreeSet<Place>> {
    let sql =
        format!("SELECT schema_name, function_name FROM duckdb_functions() WHERE lower(database_name) = lower({})", quote_text(database));
    let name = |cell: &Option<String>| cell.clone().unwrap_or_default();
    Ok(table(conn, &sql, 2)?.iter().map(|row| place(&name(&row[0]), &name(&row[1]))).collect())
}

/// Leaves out what says nothing about the query: where something was in its text, and names that are in there
/// twice.
pub(crate) fn boil_down(tree: &mut Json) {
    visit(tree, &mut |node| {
        let named = node.contains_key("qualified_name");
        let again = |key: &str| named && ["catalog", "catalog_name", "schema", "schema_name"].contains(&key);
        node.retain(|key, _| !key.starts_with("query_location") && !again(key));
    });
}

/// When a view is made again from what DuckDB wrote down, there's one more layer around every VALUES in it. This
/// takes those off, because it's still the same view.
fn peel(conn: &Connection, tree: &mut Json) -> Result<()> {
    const NAME: &str = "valueslist";
    let is = |node: &serde_json::Map<String, Json>, kind: &str| {
        node.get("type").is_some_and(|k| k == kind) && node.get("alias").is_some_and(|name| name == NAME)
    };
    // Takes one layer apart: what's in there, and the layer itself.
    let open = |mut table: Json| {
        let inside = table["subquery"]["node"]["from_table"].take();
        boil_down(&mut table);
        (inside, table)
    };
    let (_, layer) = open(parse(conn, &format!("SELECT * FROM (VALUES (1)) AS {NAME}"))?["statements"][0]["node"]["from_table"].take());
    visit(tree, &mut |node| {
        if !is(node, "SUBQUERY") {
            return;
        }
        let mut table = Json::Object(node.clone());
        while table.as_object().is_some_and(|node| is(node, "SUBQUERY")) {
            let (inside, around) = open(table);
            if around != layer {
                return;
            }
            table = inside;
        }
        // Someone can also have a table with that name.
        if let Json::Object(values) = table
            && is(&values, "EXPRESSION_LIST")
        {
            *node = values;
        }
    });
    Ok(())
}

/// What production will make of a release.
pub struct Draft {
    /// Stands for what every view asks for.
    pub queries: BTreeMap<Place, String>,
    /// The format of the file, which only matters if there isn't one yet.
    pub format: String,
}

/// Makes everything in a release once more, without its rows, in a file with the format of production, and
/// then opens that again. An older format can't keep everything, and it remembers less of how someone wrote
/// down a view: there, "text" becomes VARCHAR. `views` has their queries as they are in the rehearsal, and
/// first whatever another one reads.
pub fn draft(warehouse: &Arc<Warehouse>, conn: &Connection, database: &str, views: &[(&Relation, &str)], file: &Path) -> Result<Draft> {
    let tables: Vec<(Relation, Shape)> = catalog(conn, RELEASE)?.into_values().filter(|(_, shape)| !shape.view).collect();
    let make = |format: &str| {
        let _ = fs::remove_file(file);
        let _annex = warehouse.annex(DRAFT, file, &format!(" (STORAGE_VERSION {})", quote_text(format)))?;
        let put = |relation: &Relation, sql: &str| {
            let schema = format!("CREATE SCHEMA IF NOT EXISTS {DRAFT}.{}", quote_ident(&relation.schema));
            let done = conn.execute_batch(&schema).and_then(|()| conn.execute_batch(sql));
            done.map_err(tidy_error).with_context(|| format!("{} doesn't fit in the database file of production", title(relation)))
        };
        let all = || {
            tables.iter().try_for_each(|(relation, shape)| put(relation, &shape.sql))?;
            views.iter().try_for_each(|(relation, query)| {
                let place = Relation::table(DRAFT, &relation.schema, &relation.name).sql;
                put(relation, &format!("CREATE VIEW {place} AS ({query}\n)"))
            })
        };
        standing_in(conn, DRAFT, || in_transaction(conn, all))
    };
    let format = "SELECT tags['storage_version'] FROM duckdb_databases() WHERE lower(database_name) = lower(?)";
    let format = match conn.query_row(format, [database], |row| row.get::<_, String>(0)).optional()? {
        Some(tag) => {
            let format = tag.trim_end_matches('+').to_string();
            make(&format)?;
            format
        }
        None if make(OLD_FORMAT).is_ok() => OLD_FORMAT.into(),
        // Older programs can't read this file, but they wouldn't know what to do with what's in there either.
        None => {
            make(NEWEST)?;
            NEWEST.into()
        }
    };
    let _annex = warehouse.annex(DRAFT, file, " (READ_ONLY)")?;
    let made = catalog(conn, DRAFT)?.into_iter().filter(|(_, (_, shape))| shape.view);
    let asks = |shape: &Shape| question(conn, &[RELEASE, database], &shape.sql, true);
    Ok(Draft { queries: made.map(|(place, (_, shape))| (place, asks(&shape))).collect(), format })
}

fn unparse(conn: &Connection, tree: &Json) -> Result<String> {
    Ok(conn.query_row("SELECT json_deserialize_sql(?::JSON)", [tree.to_string()], |row| row.get(0))?)
}

/// The tree of a query. "a || b || c" is one step deeper than "a || b", and DuckDB goes on for a thousand of
/// those. A tree like that needs a lot of stack, so a release does all of its work on a thread that has it.
pub(crate) fn parse(conn: &Connection, sql: &str) -> Result<Json> {
    let sql = query_of(sql);
    // A PIVOT, for example, only works inside something else.
    for sql in [sql, &format!("SELECT * FROM ({sql}\n)")] {
        let tree = read(&conn.query_row("SELECT json_serialize_sql(?::VARCHAR)::VARCHAR", [sql], |row| row.get::<_, String>(0))?)?;
        if tree["error"] == false {
            return Ok(tree);
        }
    }
    bail!("DuckDB can't read this query")
}

fn read(text: &str) -> Result<Json> {
    let mut reader = serde_json::Deserializer::from_str(text);
    reader.disable_recursion_limit();
    Ok(Json::deserialize(&mut reader)?)
}

/// What DuckDB is going to do for a query, down to which column of which table it reads. DuckDB can't write that
/// down for everything: not for a CSV file, for example.
fn plan(conn: &Connection, sql: &str) -> Result<Json> {
    let mut plan = read(&conn.query_row("SELECT json_serialize_plan(?::VARCHAR)::VARCHAR", [sql], |row| row.get::<_, String>(0))?)?;
    if plan["error"] != false {
        bail!("DuckDB can't write down the plan of this query");
    }
    visit(&mut plan, &mut |node| node.retain(|key, _| key != "alias" && !key.starts_with("query_location")));
    Ok(plan)
}

/// Why a query would give something else if its database had another name than this one. The name may only
/// be there as the name of a database.
pub fn needs_name(conn: &Connection, sql: &str, name: &str) -> Option<&'static str> {
    const TEXT: &str = "uses the name of its database as text";
    const CATALOG: &str = "looks up what's in its database";
    const DYNAMIC: &str = "makes a query out of text while it runs, so nobody can tell what it reads";
    let lists = ["information_schema", "pg_catalog", "sqlite_master", "sqlite_schema", "duckdb_", "pragma_"];
    let itself = ["current_database", "current_catalog"];
    let dynamic = ["query", "query_table"];
    let mut why = None;
    let Ok(mut tree) = parse(conn, sql) else {
        // A PIVOT that has to find out its own columns, or something that can't be built at all. Then the
        // text itself has to do. Every other part between quotes is a value.
        let low = sql.to_lowercase();
        let value = sql.split('\'').skip(1).step_by(2).any(|text| text.contains(name));
        let catalog = lists.iter().any(|list| low.contains(list)).then_some(CATALOG);
        let made = dynamic.iter().any(|name| low.contains(&format!("{name}("))).then_some(DYNAMIC);
        return if value || itself.iter().any(|word| low.contains(word)) { Some(TEXT) } else { made.or(catalog) };
    };
    visit(&mut tree, &mut |node| {
        if node.get("function_name").and_then(Json::as_str).is_some_and(|name| dynamic.iter().any(|d| d.eq_ignore_ascii_case(name))) {
            why = Some(DYNAMIC);
        }
        for (key, value) in node {
            let texts: Vec<&str> = match value {
                Json::Array(list) => list.iter().filter_map(Json::as_str).collect(),
                value => value.as_str().into_iter().collect(),
            };
            let low: Vec<String> = texts.iter().map(|text| text.to_lowercase()).collect();
            match key.as_str() {
                "path" if low.iter().any(|name| lists.iter().any(|list| name.starts_with(list))) => why = Some(CATALOG),
                "path" | "column_names" if low.last().is_some_and(|name| itself.contains(&name.as_str())) => why = Some(TEXT),
                "path" | "column_names" | "catalog_name" | "catalog" | "schema_name" | "schema" => {}
                _ if texts.iter().any(|text| text.contains(name)) => why = Some(TEXT),
                _ => {}
            }
        }
    });
    why
}

/// Which of these tables a query reads in this database by their full name.
pub fn reads_by_name(conn: &Connection, sql: &str, database: &str, places: &BTreeSet<Place>) -> BTreeSet<Place> {
    let Ok(mut tree) = parse(conn, sql) else {
        // Then the text itself has to do.
        let (text, database) = (sql.replace('"', "").to_ascii_lowercase(), database.to_ascii_lowercase());
        let there = |(schema, name): &&Place| {
            text.contains(&format!("{database}.{schema}.{name}")) || (schema == "main" && text.contains(&format!("{database}.{name}")))
        };
        return places.iter().filter(there).cloned().collect();
    };
    let full = tables_in(&mut tree).into_iter().filter_map(|names| match &names[..] {
        [first, schema, name] => Some((first.clone(), place(schema, name))),
        // What's in "main" can do without the name of its schema.
        [first, name] => Some((first.clone(), place("main", name))),
        _ => None,
    });
    full.filter(|(first, place)| first.eq_ignore_ascii_case(database) && places.contains(place)).map(|(_, place)| place).collect()
}

/// Which of these tables a query reads in this database without ref(): by their full name, or without saying in which database they are.
pub fn reads_past_ref(conn: &Connection, sql: &str, database: &str, places: &BTreeSet<Place>) -> BTreeSet<Place> {
    let Ok(mut tree) = parse(conn, sql) else { return reads_by_name(conn, sql, database, places) };
    let found = tables_in(&mut tree).into_iter().filter_map(|names| match &names[..] {
        [first, schema, name] => first.eq_ignore_ascii_case(database).then(|| place(schema, name)),
        [first, name] if first.eq_ignore_ascii_case(database) => Some(place("main", name)),
        [schema, name] => Some(place(schema, name)),
        [name] => Some(place("main", name)),
        _ => None,
    });
    found.filter(|place| places.contains(place)).collect()
}

/// A table that a query in a rehearsal reads from somewhere else than these databases. `makes` has what this
/// project makes. That shouldn't work, but someone else in here can have a database open that happens to be
/// called that.
pub fn stranger(conn: &Connection, sql: &str, databases: &[&str], makes: &BTreeSet<Place>) -> Option<String> {
    let known = |first: &str, place: Place| {
        if first.eq_ignore_ascii_case(RELEASE) {
            makes.contains(&place)
        } else {
            databases.iter().any(|name| name.eq_ignore_ascii_case(first))
        }
    };
    let strange = |names: &Vec<String>| match &names[..] {
        [first, schema, name] => !known(first, place(schema, name)),
        // That's in "main", or the first name is that of a schema.
        [first, name] => !known(first, place("main", name)) && !makes.iter().any(|(schema, _)| schema.eq_ignore_ascii_case(first)),
        _ => false,
    };
    tables_in(&mut parse(conn, sql).ok()?).into_iter().find(strange).map(|names| names.join("."))
}

/// The names of the tables that a query reads, in parts.
fn tables_in(tree: &mut Json) -> Vec<Vec<String>> {
    let (mut found, mut own) = (Vec::new(), BTreeSet::new());
    visit(tree, &mut |node| {
        if let Some(ctes) = node.get("cte_map").and_then(|ctes| ctes["map"].as_array()) {
            own.extend(ctes.iter().filter_map(|cte| cte["key"].as_str()).map(str::to_ascii_lowercase));
        }
        // Functions and types have names like that too.
        let table = node.get("type").is_some_and(|kind| kind == "BASE_TABLE");
        if let Some(path) = node.get("qualified_name").filter(|_| table).and_then(|name| name["path"].as_array()) {
            found.push(path.iter().filter_map(Json::as_str).map(String::from).collect::<Vec<_>>());
        }
    });
    // What a query makes itself, using WITH, can have the same name as a table.
    found.retain(|names| names.len() != 1 || !own.contains(&names[0].to_ascii_lowercase()));
    found
}

fn visit(node: &mut Json, look: &mut impl FnMut(&mut serde_json::Map<String, Json>)) {
    match node {
        Json::Object(map) => {
            look(map);
            map.values_mut().for_each(|value| visit(value, look));
        }
        Json::Array(list) => list.iter_mut().for_each(|value| visit(value, look)),
        _ => {}
    }
}

/// What comes after "CREATE VIEW … AS".
fn query_of(sql: &str) -> &str {
    parts_of(sql).1
}

/// The names that a view gives to its columns before "AS", if it does that, and its query. A name in quotes can
/// have anything in it.
fn parts_of(sql: &str) -> (&str, &str) {
    if !sql.starts_with("CREATE VIEW ") {
        return ("", sql);
    }
    let (mut quoted, mut list) = (false, None);
    for (i, c) in sql.char_indices() {
        quoted ^= c == '"';
        if !quoted && c == '(' {
            list.get_or_insert(i);
        }
        if !quoted && sql[i..].starts_with(" AS ") {
            return (&sql[list.unwrap_or(i)..i], &sql[i + 4..]);
        }
    }
    ("", sql)
}

/// Puts views in an order in which each one can be made: first whatever it reads.
fn in_order(conn: &Connection, views: Vec<&Step>) -> Vec<Step> {
    let reads = |step: &Step| -> BTreeSet<Place> {
        let Goal::View { statements, .. } = &step.goal else { return BTreeSet::new() };
        let Ok(mut tree) = parse(conn, &statements[0]) else { return BTreeSet::new() };
        let place_of = |names: Vec<String>| match &names[..] {
            [name] => Some(place("main", name)),
            [first, name] if first.eq_ignore_ascii_case(&step.relation.database) => Some(place("main", name)),
            [.., schema, name] => Some(place(schema, name)),
            [] => None,
        };
        tables_in(&mut tree).into_iter().filter_map(place_of).collect()
    };
    let mut left: Vec<(&Step, BTreeSet<Place>)> = views.into_iter().map(|step| (step, reads(step))).collect();
    let mut sorted = Vec::new();
    while !left.is_empty() {
        let open: BTreeSet<Place> = left.iter().map(|(step, _)| place_of(&step.relation)).collect();
        let free = |(step, reads): &(&Step, BTreeSet<Place>)| reads.iter().all(|r| *r == place_of(&step.relation) || !open.contains(r));
        // There's always one, unless something here was read wrong. DuckDB then says what's missing.
        let next = left.iter().position(free).unwrap_or(0);
        sorted.push(left.remove(next).0.clone());
    }
    sorted
}

/// What should be in one place in production.
#[derive(Clone, Debug)]
pub struct Step {
    pub relation: Relation,
    /// What's there now.
    pub before: Option<Shape>,
    pub goal: Goal,
}

#[derive(Clone, Debug)]
pub enum Goal {
    /// It stays the way it is. This only makes sure that it still is.
    Same,
    /// An exact copy of this table.
    Table(Relation, Box<Shape>),
    /// What these statements make. It has to become this, if anyone looked at it before.
    View {
        statements: Vec<String>,
        shape: Option<Box<Shape>>,
    },
    Nothing,
}

/// The first thing anyone wants to know when a release doesn't work out.
pub const UNTOUCHED: &str = "Production stays the way it is";

const LIVE: &str = "The release that's live";

/// Something isn't what it was during the rehearsal, so what someone saw isn't what would happen now.
#[derive(Debug)]
pub struct Outdated(pub Vec<String>);

impl fmt::Display for Outdated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} changed after this rehearsal. Rehearse it again, so you know what goes out.", self.0.join(", "))
    }
}

impl std::error::Error for Outdated {}

/// What's in production now, as long as that's what was there before.
fn unmoved(conn: &Connection, database: &str, steps: &[Step], exact: bool) -> Result<BTreeMap<Place, Shape>> {
    let places: Vec<Place> = steps.iter().map(|step| place_of(&step.relation)).collect();
    let now = shapes(conn, database, &places)?;
    let moved = steps.iter().zip(&places).filter(|(step, place)| match (&step.before, now.get(place)) {
        (Some(before), Some(now)) => !before.same(now, exact),
        (before, now) => before.is_some() != now.is_some(),
    });
    let moved: Vec<String> = moved.map(|(step, _)| title(&step.relation)).collect();
    if moved.is_empty() { Ok(now) } else { Err(Outdated(moved).into()) }
}

/// Something that isn't what it was before.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Changed {
    pub schema: String,
    pub name: String,
    pub before: Option<Shape>,
    pub after: Option<Shape>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    #[default]
    Deploy,
    Refresh,
    Undo,
}

/// A line in the list of releases that production keeps itself.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Entry {
    pub number: u64,
    pub id: String,
    pub project: String,
    pub target: String,
    pub what: What,
    /// In seconds since 1970, and the way people write it here.
    pub released_at: u64,
    pub moment: String,
    pub git_commit: Option<String>,
    /// The number of the deploy that brought this version of the project.
    pub version: u64,
    /// Every table and view that isn't what it was before.
    pub tables: Vec<String>,
    /// How many attacks the gremlin tried, and which ones got through.
    pub attacks: u64,
    pub got_through: Vec<String>,
    /// The number of the release that this one took back.
    pub undoes: Option<u64>,
    /// These stand for the files of the project, and for what it takes to undo this. Both are in
    /// .gremlin, where anything can happen to them.
    pub files_hash: Option<String>,
    pub undo_hash: Option<String>,
}

fn list_of_releases(database: &str) -> Relation {
    Relation::table(database, JOURNAL, "releases")
}

/// Every release that production knows about, the oldest first.
pub fn journal(conn: &Connection, database: &str) -> Result<Vec<Entry>> {
    let list = list_of_releases(database);
    if table_type(conn, &list)?.is_none() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT to_json({{number: number, id: id, project: project, target: target, what: what,
            released_at: epoch(released_at)::BIGINT, moment: strftime(released_at, '%Y-%m-%d %H:%M'), git_commit: git_commit,
            version: version, tables: tables::JSON, attacks: attacks, got_through: got_through::JSON, undoes: undoes,
            files_hash: files_hash, undo_hash: undo_hash}})::VARCHAR
         FROM {} ORDER BY number",
        list.sql
    );
    let rows = table(conn, &sql, 1).context("Production has a list of releases that Gremlin can't read")?;
    let read = |row: Vec<Option<String>>| Ok(serde_json::from_str(row[0].as_deref().unwrap_or_default())?);
    rows.into_iter().map(read).collect::<Result<_>>().context("Production has a list of releases that Gremlin can't read")
}

/// The releases of a project that weren't taken back, the oldest first. The last one is live.
pub fn standing<'a>(entries: &'a [Entry], project: &str, target: &str) -> Vec<&'a Entry> {
    let undone: BTreeSet<u64> = entries.iter().filter_map(|entry| entry.undoes).collect();
    let ours = |entry: &&Entry| entry.project == project && entry.target == target;
    entries.iter().filter(ours).filter(|entry| entry.what != What::Undo && !undone.contains(&entry.number)).collect()
}

fn write_down(conn: &Connection, database: &str, entry: &mut Entry) -> Result<()> {
    let list = list_of_releases(database).sql;
    // Only the simplest kinds of columns. Programs with an older DuckDB also use this file, and version 1.0 crashes on
    // a column with nothing but empty lists as soon as it wants to save something, even if it's in another table.
    conn.execute_batch(&format!(
        "CREATE SCHEMA IF NOT EXISTS {}.{JOURNAL};
         CREATE TABLE IF NOT EXISTS {list} (number BIGINT, id VARCHAR, project VARCHAR, target VARCHAR, what VARCHAR,
            released_at TIMESTAMPTZ, git_commit VARCHAR, version BIGINT, tables VARCHAR, attacks BIGINT, got_through VARCHAR,
            undoes BIGINT, files_hash VARCHAR, undo_hash VARCHAR)",
        quote_ident(database)
    ))
    .map_err(tidy_error)?;
    entry.number = conn.query_row(&format!("SELECT coalesce(max(number), 0) + 1 FROM {list}"), [], |r| r.get(0)).map_err(tidy_error)?;
    if entry.version == 0 {
        entry.version = entry.number;
    }
    let texts = |list: &[String]| serde_json::to_string(list);
    let what = serde_json::to_value(entry.what)?;
    conn.execute(
        &format!(
            "INSERT INTO {list} (number, id, project, target, what, released_at, git_commit, version, tables, attacks, got_through,
                undoes, files_hash, undo_hash)
             VALUES (?, ?, ?, ?, ?, now(), ?, ?, ?, ?, ?, ?, ?, ?)"
        ),
        params![
            entry.number,
            entry.id,
            entry.project,
            entry.target,
            what.as_str(),
            entry.git_commit,
            entry.version,
            texts(&entry.tables)?,
            entry.attacks,
            texts(&entry.got_through)?,
            entry.undoes,
            entry.files_hash,
            entry.undo_hash,
        ],
    )
    .map_err(tidy_error)?;
    let written = journal(conn, database)?.into_iter().find(|other| other.id == entry.id);
    *entry = written.context("Production's list of releases doesn't keep what's written in it")?;
    Ok(())
}

/// Changes in production that belong together.
pub struct Swap<'a> {
    pub warehouse: &'a Warehouse,
    pub profile: &'a Profile,
    pub shift: &'a Shift,
    pub steps: &'a [Step],
    /// The id of the release that was live when someone decided on this.
    pub live: Option<&'a str>,
    /// Schemas that can go when there's nothing left in them.
    pub leftovers: &'a [String],
    /// Whether this version of DuckDB also looked at what was there before.
    pub exact: bool,
    /// Stands for the file with the tables that this replaces, if there are any.
    pub saved: Option<&'a str>,
    /// The format of production, if there's nothing there yet.
    pub format: &'a str,
    pub enough: &'a Patience<'a>,
}

/// Carries out every step at once, or none of them. This is the only function that writes in production.
///
/// `seal` runs right before the end, when it's clear what changed. If that fails, nothing changes. Returns
/// the list of releases, which ends with the new one.
pub fn change(swap: &Swap, mut entry: Entry, seal: impl FnOnce(&Record) -> Result<()>) -> Result<Vec<Entry>> {
    let Swap { warehouse, profile, shift, steps, live, leftovers, exact, saved, format, enough } = *swap;
    let (id, database) = (entry.id.clone(), profile.main.as_deref().context("There is no database to change")?);
    let places: Vec<Place> = steps.iter().map(|step| place_of(&step.relation)).collect();
    let lease = shift.unless_stopped(warehouse.unlock(database, &profile.databases, format, enough).context(UNTOUCHED))?;
    let look = warehouse.connect()?;
    shift.watch(std::slice::from_ref(&look));
    // Another Gremlin may have been here in the meantime.
    let entries = journal(&look, database).context(UNTOUCHED)?;
    if standing(&entries, &entry.project, &entry.target).last().map(|entry| entry.id.as_str()) != live {
        return Err(anyhow!(Outdated(vec![LIVE.into()])).context(UNTOUCHED));
    }
    let now = shift.unless_stopped(unmoved(&look, database, steps, exact).context(UNTOUCHED))?;

    // From here on, nobody can stop it halfway. Whoever tries waits until it's done.
    shift.watch(&[]);
    let conn = if entry.what == What::Undo { scribe(warehouse)? } else { warehouse.connect()? };
    stand_in(&conn, database)?;
    let ready = Cell::new(false);
    let result = in_transaction(&conn, || {
        let had = schemas(&conn, database)?;
        for (step, place) in steps.iter().zip(&places) {
            if let (Some(old), false) = (now.get(place), matches!(step.goal, Goal::Same)) {
                let kind = if old.view { "VIEW" } else { "TABLE" };
                conn.execute_batch(&format!("DROP {kind} {}", step.relation.sql)).map_err(tidy_error)?;
            }
        }
        for step in steps {
            if let Goal::Table(from, shape) = &step.goal {
                lay(&conn, shape, from, &step.relation)?;
            }
        }
        for step in steps {
            if let Goal::View { statements, .. } = &step.goal {
                let schema = format!("CREATE SCHEMA IF NOT EXISTS {}.{}", quote_ident(database), quote_ident(&step.relation.schema));
                let made = [schema].iter().chain(statements).try_for_each(|sql| conn.execute_batch(sql));
                made.map_err(tidy_error).with_context(|| format!("The view {} can't be made", title(&step.relation)))?;
            }
        }

        let full = filled(&conn, database)?;
        for schema in leftovers.iter().filter(|schema| had.contains(*schema) && !full.contains(*schema)) {
            conn.execute_batch(&format!("DROP SCHEMA {}.{}", quote_ident(database), quote_ident(schema))).map_err(tidy_error)?;
        }

        let mut after = shapes(&conn, database, &places)?;
        for (step, place) in steps.iter().zip(&places) {
            // For now it still has the words that someone typed.
            if let (Goal::View { shape: Some(shape), .. }, Some(after)) = (&step.goal, after.get_mut(place)) {
                after.query.clone_from(&shape.query);
            }
        }
        let mut changed = Vec::new();
        for (step, place) in steps.iter().zip(&places) {
            let (before, after) = (now.get(place), after.get(place));
            let right = match (&step.goal, after) {
                (Goal::Table(_, shape), Some(after)) => after.same(shape, true),
                // It reads something that isn't what it was.
                (Goal::View { shape: Some(shape), .. }, Some(after)) if after.view && !after.broken && after.columns != shape.columns => {
                    return Err(Outdated(vec![title(&step.relation)]).into());
                }
                (Goal::View { .. }, Some(after)) => after.view && !after.broken,
                // The same, but now there's nothing left of it.
                (Goal::Same, Some(after)) if after.broken => return Err(Outdated(vec![title(&step.relation)]).into()),
                (Goal::Nothing, None) | (Goal::Same, _) => true,
                _ => false,
            };
            if !right {
                bail!("{} didn't become what it should be", title(&step.relation));
            }
            // A view remembers its columns, so one that got others has to be made again to go back.
            let same = |(before, after): (&Shape, &Shape)| before.same(after, true) && before.columns == after.columns;
            let kept = before.zip(after).is_some_and(same) || (before.is_none() && after.is_none());
            if !kept {
                let Relation { schema, name, .. } = step.relation.clone();
                changed.push(Changed { schema, name, before: before.cloned(), after: after.cloned() });
            }
        }
        entry.tables = changed.iter().map(|c| title(&Relation::table(database, &c.schema, &c.name))).collect();
        let mut record = Record {
            entry,
            file: leads_to(profile.place()?),
            saved: saved.map(String::from),
            duckdb: version(&conn)?,
            makes: steps.iter().map(|step| title(&step.relation)).collect(),
            changed,
            schemas: schemas(&conn, database)?.difference(&had).cloned().collect(),
        };
        if record.entry.what != What::Undo {
            record.entry.undo_hash = Some(record.hash()?);
        }
        write_down(&conn, database, &mut record.entry)?;
        seal(&record)?;
        ready.set(true);
        Ok(())
    });

    // DuckDB can say yes to a transaction that already went wrong, and an error while saving doesn't say
    // whether it was saved. The list of releases was part of it, so that knows.
    let written = |conn: &Connection| {
        let entries = journal(conn, database)?;
        Ok(entries.iter().any(|other| other.id == id).then_some(entries))
    };
    let error = match result.map(|()| written(&conn)) {
        Ok(Ok(Some(entries))) => return Ok(entries),
        Ok(Ok(None)) => bail!("{UNTOUCHED}: DuckDB didn't keep the changes"),
        Err(error) if !ready.get() => return Err(error.context(UNTOUCHED)),
        Ok(Err(error)) | Err(error) => error,
    };
    // Then it's time for a fresh look.
    drop((look, conn, lease));
    let find = || -> Result<Option<Vec<Entry>>> {
        let lease = warehouse.lease_patiently(&profile.databases, &|_| false)?;
        lease.errors.get(database).map_or(Ok(()), |why| Err(anyhow!(why.clone())))?;
        written(&warehouse.connect()?)
    };
    match find() {
        Ok(Some(entries)) => Ok(entries),
        Ok(None) => Err(error.context(UNTOUCHED)),
        Err(_) => {
            Err(error.context("Gremlin can't tell whether this release went through. The list in gremlin.releases, in production, knows"))
        }
    }
}

fn schemas(conn: &Connection, database: &str) -> Result<BTreeSet<String>> {
    let sql = format!("SELECT schema_name FROM duckdb_schemas() WHERE lower(database_name) = lower({})", quote_text(database));
    Ok(table(conn, &sql, 1)?.into_iter().filter_map(|mut row| row.pop().flatten()).collect())
}

/// The schemas that have anything in them. DuckDB doesn't let go of those, and someone may have put
/// something there that Gremlin has nothing to do with.
fn filled(conn: &Connection, database: &str) -> Result<BTreeSet<String>> {
    let lists = ["duckdb_tables", "duckdb_views", "duckdb_sequences", "duckdb_types", "duckdb_functions"];
    let name = quote_text(database);
    let parts = lists.map(|list| format!("SELECT schema_name FROM {list}() WHERE lower(database_name) = lower({name})"));
    Ok(table(conn, &parts.join(" UNION "), 1)?.into_iter().filter_map(|mut row| row.pop().flatten()).collect())
}

/// Everything that's needed to take back a release, in a folder of its own.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub entry: Entry,
    /// The file of the production database.
    pub file: PathBuf,
    /// Stands for the file with the tables that this replaced, down to the last byte.
    pub saved: Option<String>,
    /// The version of DuckDB that looked at the tables.
    pub duckdb: String,
    /// Every table and view of the project, also the ones that stayed the same.
    pub makes: Vec<String>,
    pub changed: Vec<Changed>,
    /// Schemas that weren't there before.
    pub schemas: Vec<String>,
}

pub const RECORD: &str = "release.json";
pub const BEFORE: &str = "before.duckdb";

pub fn version(conn: &Connection) -> Result<String> {
    Ok(conn.query_row("SELECT library_version FROM pragma_version()", [], |r| r.get(0))?)
}

impl Record {
    pub fn write(&self, folder: &Path) -> Result<()> {
        let mut file = fs::File::create(folder.join(RECORD))?;
        file.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        Ok(file.sync_all()?)
    }

    pub fn read(folder: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&fs::read(folder.join(RECORD))?)?)
    }

    /// Stands for everything but the entry, which has this in it.
    pub fn hash(&self) -> Result<String> {
        Ok(Self::hash_of(serde_json::to_value(self)?))
    }

    /// Goes by what's written down, also when that's more or less than this version of Gremlin knows about.
    /// Otherwise, nobody could undo a release after an update.
    fn hash_of(mut written: Json) -> String {
        written.as_object_mut().map(|parts| parts.remove("entry"));
        hex(&Sha256::digest(written.to_string()))
    }

    /// The record of this release, as long as it's what Gremlin wrote down when it went out.
    pub fn of(entry: &Entry, folder: &Path) -> Result<Self> {
        let text = fs::read(folder.join(RECORD)).with_context(|| made_elsewhere(entry))?;
        let written: Json = serde_json::from_slice(&text).unwrap_or_default();
        if entry.undo_hash != Some(Self::hash_of(written.clone())) {
            bail!(
                "Something changed {} after release {}, so Gremlin can't trust it any more.",
                folder.join(RECORD).display(),
                entry.number
            );
        }
        serde_json::from_value(written).with_context(|| format!("Another version of Gremlin made release {}", entry.number))
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Stands for a file, down to the last byte.
fn hash_file(path: &Path, shift: &Shift) -> Result<String> {
    let (mut file, mut all, mut part) = (fs::File::open(path)?, Sha256::new(), vec![0; 1 << 20]);
    loop {
        match shift.unless_stopped(Ok(file.read(&mut part)?))? {
            0 => return Ok(hex(&all.finalize())),
            size => all.update(&part[..size]),
        }
    }
}

pub fn made_elsewhere(entry: &Entry) -> String {
    format!("Release {} was made somewhere else. What belongs to it isn't in this project's .gremlin folder", entry.number)
}

/// Whether this looks like something that Gremlin made up to tell releases apart.
pub fn is_id(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The folder of a release. Its id comes from a list that others can write in, so it isn't a path until
/// it looks like one of Gremlin's own.
pub fn folder_of(releases: &Path, entry: &Entry) -> Result<PathBuf> {
    if !is_id(&entry.id) {
        bail!("Release {} has an id that isn't from Gremlin: {:?}", entry.number, entry.id);
    }
    Ok(releases.join(&entry.id))
}

/// The tables that will be replaced or dropped.
fn leaving(steps: &[Step]) -> Vec<(&Relation, &Shape)> {
    let old = steps.iter().filter(|step| !matches!(step.goal, Goal::Same));
    old.filter_map(|step| Some((&step.relation, step.before.as_ref().filter(|before| !before.view)?))).collect()
}

/// A connection for definitions that DuckDB wrote down itself. An older file only remembers the old way to
/// write a lambda, and DuckDB doesn't normally accept that any more.
fn scribe(warehouse: &Warehouse) -> Result<Connection> {
    let conn = warehouse.connect()?;
    conn.execute_batch("SET lambda_syntax = 'ENABLE_SINGLE_ARROW'")?;
    Ok(conn)
}

/// Finds out early whether everything can be put back later, by making the same tables without their rows and
/// the same views.
pub fn can_undo(warehouse: &Arc<Warehouse>, database: &str, steps: &[Step], shift: &Shift) -> Result<()> {
    let _annex = warehouse.annex(SAVED, Path::new(":memory:"), "")?;
    let conn = scribe(warehouse)?;
    // A view can read files from far away.
    shift.watch(std::slice::from_ref(&conn));
    leaving(steps).into_iter().try_for_each(|(relation, shape)| {
        let nothing = Relation { sql: format!("(FROM {} LIMIT 0)", relation.sql), ..relation.clone() };
        copy(&conn, shape, &nothing, &saved(relation)).context(NO_WAY_BACK)
    })?;
    let old = steps.iter().filter(|step| !matches!(step.goal, Goal::Same));
    let mut views = old.filter_map(|step| Some((&step.relation, step.before.as_ref().filter(|before| before.view && !before.broken)?)));
    // All that's left of those is what DuckDB wrote down, so it has to be able to read that itself.
    let reads = |(relation, shape): (&Relation, &Shape)| {
        let query = query_of(&shape.sql).trim_end().trim_end_matches(';');
        let read = columns(&conn, &format!("({query}\n)"));
        read.map(drop).with_context(|| format!("{NO_WAY_BACK}. DuckDB can't read the definition of {} any more", title(relation)))
    };
    // There's nothing to put back if there's no database yet.
    if views.clone().next().is_none() { Ok(()) } else { standing_in(&conn, database, || views.try_for_each(reads)) }
}

const NO_WAY_BACK: &str = "This release couldn't be undone";

/// Copies every table that will be replaced or dropped to another file, so that it can be put back. Returns
/// what stands for that file, if there is one.
pub fn save(
    warehouse: &Arc<Warehouse>,
    profile: &Profile,
    steps: &[Step],
    file: &Path,
    shift: &Shift,
    enough: &Patience,
) -> Result<Option<String>> {
    let old = leaving(steps);
    let lease = opened(warehouse.lease_patiently(&profile.databases, enough)?, profile)?;
    let conn = scribe(warehouse)?;
    shift.watch(std::slice::from_ref(&conn));
    unmoved(&conn, profile.main.as_deref().unwrap_or_default(), steps, true)?;
    check_space(&conn, profile, steps, file)?;
    if old.is_empty() {
        return Ok(None);
    }
    let annex = warehouse.annex(SAVED, file, "")?;
    for (relation, shape) in &old {
        copy(&conn, shape, relation, &saved(relation)).context(NO_WAY_BACK)?;
    }
    let places: Vec<Place> = old.iter().map(|(relation, _)| place_of(relation)).collect();
    let copies = shapes(&conn, SAVED, &places)?;
    for ((relation, shape), place) in old.iter().zip(&places) {
        if !copies.get(place).is_some_and(|copy| copy.same(shape, true)) {
            bail!("The copy of {} isn't the same as the table itself. {NO_WAY_BACK}.", title(relation));
        }
    }
    conn.execute_batch(&format!("CHECKPOINT {SAVED}")).map_err(tidy_error)?;
    drop((conn, annex, lease));
    hash_file(file, shift).map(Some)
}

fn saved(relation: &Relation) -> Relation {
    Relation::table(SAVED, &relation.schema, &relation.name)
}

/// Makes sure that production itself can be read. It may not exist yet: then it's an empty one.
pub fn opened<'a>(lease: Lease<'a>, profile: &Profile) -> Result<Lease<'a>> {
    let database = profile.main.as_deref().unwrap_or_default();
    if let Some(why) = lease.errors.get(database).filter(|_| profile.place().is_ok_and(Path::exists)) {
        match holder(why) {
            Some(program) => bail!("{program} has {database} open for writing. Close it and try again."),
            None => bail!("{database} can't be opened. {why}"),
        }
    }
    Ok(lease)
}

/// How many bytes a table takes up in its file.
fn size(conn: &Connection, relation: &Relation) -> u64 {
    let blocks = format!(
        "SELECT count(DISTINCT block) FROM (SELECT unnest([block_id] || coalesce(additional_block_ids, [])) AS block
         FROM pragma_storage_info({})) WHERE block >= 0",
        quote_text(&relation.sql)
    );
    let one =
        format!("SELECT block_size FROM pragma_database_size() WHERE lower(database_name) = lower({})", quote_text(&relation.database));
    let ask = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, u64>(0)).unwrap_or(0);
    ask(&blocks) * ask(&one)
}

/// A disk that's too full is also noticed halfway, but then the file has already grown. `file` is where the
/// old tables go.
pub fn check_space(conn: &Connection, profile: &Profile, steps: &[Step], file: &Path) -> Result<()> {
    let (database, old) = (profile.place()?, leaving(steps));
    let new = steps.iter().filter_map(|step| if let Goal::Table(from, _) = &step.goal { Some(size(conn, from)) } else { None });
    // A table that was only just written can still be in the file next to the database.
    let mut log = database.as_os_str().to_owned();
    log.push(".wal");
    let waiting = fs::metadata(log).map_or(0, |about| about.len());
    let old = if old.is_empty() { 0 } else { old.iter().map(|(relation, _)| size(conn, relation)).sum::<u64>() + waiting };
    let needs = [(file.parent(), old), (database.parent(), new.sum())];
    let [Some((saves, first)), Some((live, second))] = needs.map(|(folder, need)| Some((folder?, need))) else { return Ok(()) };
    let one_disk = same_disk(saves, live);
    for (folder, need) in [(saves, first + if one_disk { second } else { 0 }), (live, second + if one_disk { first } else { 0 })] {
        if let Some(free) = free_space(folder).filter(|free| *free < need + SPARE) {
            // Nobody knows the folder that Gremlin made by itself.
            let own = folder.ancestors().find(|parent| parent.ends_with(".gremlin")).and_then(Path::parent);
            bail!(
                "There isn't enough room on the disk of {}. This needs {}, and there is {}.",
                own.unwrap_or(folder).display(),
                megabytes(need + SPARE),
                megabytes(free)
            );
        }
    }
    Ok(())
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1 << 20))
}

#[cfg(unix)]
fn free_space(folder: &Path) -> Option<u64> {
    let about = rustix::fs::statvfs(folder).ok()?;
    Some(about.f_bavail * about.f_frsize)
}

#[cfg(unix)]
fn same_disk(one: &Path, other: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let disk = |folder: &Path| fs::metadata(folder).map(|about| about.dev()).ok();
    disk(one) == disk(other)
}

#[cfg(not(unix))]
fn free_space(_: &Path) -> Option<u64> {
    None
}

#[cfg(not(unix))]
fn same_disk(_: &Path, _: &Path) -> bool {
    false
}

/// A release that went out, with what it takes to undo it.
pub struct Past {
    pub entry: Entry,
    pub record: Record,
    folder: PathBuf,
}

impl Past {
    /// `releases` is the folder that has all of them.
    pub fn of(releases: &Path, entry: &Entry) -> Result<Self> {
        let folder = folder_of(releases, entry)?;
        Ok(Self { entry: entry.clone(), record: Record::of(entry, &folder)?, folder })
    }

    /// Whether it replaced or dropped any tables. Without those, there's nothing that has to be saved.
    fn had_tables(&self) -> bool {
        self.record.changed.iter().any(|changed| changed.before.as_ref().is_some_and(|before| !before.view))
    }
}

/// Finds the last release, if it can still be undone. `releases` is the folder that has all of them.
pub fn last(releases: &Path, entries: &[Entry], project: &str, profile: &Profile) -> Result<Past> {
    let standing = standing(entries, project, &profile.target);
    let Some(entry) = standing.last() else { bail!("There is no release of {project} in {} to undo.", profile.target) };
    let past = Past::of(releases, entry)?;
    if past.had_tables() && !past.folder.join(BEFORE).exists() {
        bail!(
            "The tables from before release {} are gone. Gremlin keeps those of the last {KEPT}. You can deploy an older version again with --from.",
            entry.number
        );
    }
    Ok(past)
}

/// Puts back what was there before a release, and removes what it had added.
pub fn undo(
    warehouse: &Arc<Warehouse>,
    profile: &Profile,
    past: &Past,
    id: String,
    shift: &Shift,
    enough: &Patience,
) -> Result<Vec<Entry>> {
    let database = profile.main.as_deref().context("There is no database to change")?;
    let conn = warehouse.connect()?;
    shift.watch(std::slice::from_ref(&conn));
    let exact = past.record.duckdb == version(&conn)?;
    let file = past.folder.join(BEFORE);
    // This version of DuckDB can't tell whether those are still the same values, but it's still the same file.
    if !exact && file.exists() && past.record.saved != Some(hash_file(&file, shift)?) {
        bail!("{UNTOUCHED}: Something changed {} after release {}", file.display(), past.entry.number);
    }
    let annex = file.exists().then(|| warehouse.annex(SAVED, &file, " (READ_ONLY)")).transpose()?;
    let changed = &past.record.changed;
    let places: Vec<Place> = changed.iter().map(|c| place(&c.schema, &c.name)).collect();
    // Looked at again, because another version of DuckDB may have saved them.
    let mut copies = if annex.is_some() { shift.unless_stopped(shapes(&conn, SAVED, &places))? } else { BTreeMap::new() };
    let mut steps = Vec::new();
    for (change, place) in changed.iter().zip(&places) {
        let relation = Relation::table(database, &change.schema, &change.name);
        let goal = match &change.before {
            None => Goal::Nothing,
            // It gave nothing but an error, and DuckDB doesn't let anyone make a view like that.
            Some(view) if view.broken => Goal::Nothing,
            // Whatever it reads may have other columns by now, and that's fine.
            Some(view) if view.view => {
                Goal::View { statements: [&view.sql].into_iter().chain(&view.extras).cloned().collect(), shape: None }
            }
            Some(table) => match copies.remove(place).filter(|copy| copy.same(table, exact)) {
                Some(copy) => Goal::Table(saved(&relation), Box::new(copy)),
                None => bail!("{UNTOUCHED}: The saved copy of {} is damaged", title(&relation)),
            },
        };
        steps.push(Step { relation, before: change.after.clone(), goal });
    }
    let (views, mut steps): (Vec<Step>, Vec<Step>) = steps.into_iter().partition(|step| matches!(step.goal, Goal::View { .. }));
    steps.extend(in_order(&conn, views.iter().collect()));
    drop(conn);
    let entry = Entry {
        id,
        project: past.entry.project.clone(),
        target: past.entry.target.clone(),
        what: What::Undo,
        undoes: Some(past.entry.number),
        ..Entry::default()
    };
    let live = Some(past.entry.id.as_str());
    let leftovers = &past.record.schemas;
    let swap = Swap { warehouse, profile, shift, steps: &steps, live, leftovers, exact, saved: None, format: OLD_FORMAT, enough };
    change(&swap, entry, |_| Ok(())).map_err(|error| match error.downcast_ref::<Outdated>() {
        Some(Outdated(names)) if names.iter().any(|name| name == LIVE) => {
            anyhow!("{UNTOUCHED}: Release {} isn't the last one any more", past.entry.number)
        }
        Some(Outdated(names)) => anyhow!(
            "{UNTOUCHED}: Something else changed {} since release {}, and undoing it would throw that away",
            names.join(", "),
            past.entry.number
        ),
        None => error,
    })
}

/// Throws away the saved tables of releases that nobody can undo any more. The project files of every
/// deploy stay, and so does what's known about every release that can become the one that's live again.
pub fn forget(releases: &Path, entries: &[Entry], project: &str, profile: &Profile) {
    let mut known = Vec::new();
    for (i, entry) in standing(entries, project, &profile.target).into_iter().rev().enumerate() {
        known.push(entry.id.as_str());
        // Whoever undoes everything that's newer gets here, and no further.
        if i >= KEPT && Past::of(releases, entry).is_ok_and(|past| past.had_tables()) {
            break;
        }
    }
    let undoable = &known[..known.len().min(KEPT)];
    let newest = entries.last().map_or(0, |entry| entry.number);
    for folder in fs::read_dir(releases).into_iter().flatten().flatten() {
        // A link can lead to the folder of another release.
        if !folder.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let folder = folder.path();
        let Ok(record) = Record::read(&folder) else { continue };
        // Another Gremlin can be ahead of this list. Whatever is newer isn't old.
        let ours = record.entry.project == project && record.entry.target == profile.target && record.entry.number <= newest;
        if !ours || !profile.place().is_ok_and(|place| leads_to(place) == record.file) {
            continue;
        }
        // Only production's list knows which ones are still needed, whatever it says in the folder itself.
        let Some(id) = folder.file_name().and_then(|name| name.to_str()).filter(|name| is_id(name)) else { continue };
        if !undoable.contains(&id) {
            let _ = fs::remove_file(folder.join(BEFORE));
        }
        if !known.contains(&id) && !folder.join("project").is_dir() {
            let _ = fs::remove_dir_all(&folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_from_an_older_duckdb_asks_for_the_same() {
        let conn = Connection::open_in_memory().unwrap();
        let ask = |sql: &str| question(&conn, &["gremlin_release", "live"], sql, false);
        let old = r#"CREATE VIEW names AS SELECT main."trim"(live.main.people."name") AS "name", live.main.people AS "all" FROM live.main.people;"#;
        let new =
            r#"CREATE VIEW names AS SELECT "trim"(main.people."name") AS "name", main.people AS "all" FROM gremlin_release.main.people;"#;
        assert_eq!(ask(old), ask(new));
        assert_ne!(ask(new), ask(&new.replace("gremlin_release.", "other.")));
        // Someone made this function, and there can be another one with the same name.
        assert_ne!(ask(&old.replace("main.\"trim\"", "tools.\"trim\"")), ask(new));
    }

    #[test]
    fn a_view_that_was_made_again_asks_for_the_same() {
        let conn = Connection::open_in_memory().unwrap();
        let ask = |sql: &str| question(&conn, &["live"], sql, false);
        let queries = [
            "SELECT * FROM (VALUES (1, 'a'), (2, 'b')) v(a, b)",
            "VALUES (1), (2)",
            "WITH x AS (VALUES (1)) SELECT (VALUES (2)) AS n, * FROM x JOIN (VALUES (3)) AS valueslist ON true",
        ];
        for query in queries {
            conn.execute_batch(&format!("CREATE OR REPLACE VIEW v AS {query}")).unwrap();
            let written = || -> String { conn.query_row("SELECT sql FROM duckdb_views() WHERE NOT internal", [], |r| r.get(0)).unwrap() };
            let first = written();
            for _ in 0..3 {
                conn.execute_batch(&written().replacen("CREATE VIEW", "CREATE OR REPLACE VIEW", 1)).unwrap();
            }
            assert_ne!(written(), first);
            assert_eq!(ask(&written()), ask(&first));
            assert_eq!(ask(&first), ask(query));
        }
        // These aren't the same.
        let other = "SELECT * FROM (SELECT * FROM (VALUES (1), (2)) AS valueslist LIMIT 1) AS valueslist";
        assert_ne!(ask(other), ask("VALUES (1), (2)"));
        assert_ne!(ask("VALUES (1)"), ask("VALUES (2)"));
        // This one reads a table that happens to be called that. Without the layer, it would have a rowid.
        let table = "SELECT * FROM (SELECT * FROM valueslist AS valueslist) AS valueslist";
        assert_ne!(ask(table), ask("SELECT * FROM valueslist AS valueslist"));
    }

    #[test]
    fn a_view_with_other_names_for_its_columns_is_another_view() {
        let conn = Connection::open_in_memory().unwrap();
        let ask = |make: &str| {
            conn.execute_batch(&format!("CREATE OR REPLACE VIEW {make}")).unwrap();
            let sql: String = conn.query_row("SELECT sql FROM duckdb_views() WHERE NOT internal", [], |r| r.get(0)).unwrap();
            question(&conn, &["live"], &sql, false)
        };
        let plain = ask("v AS SELECT 1 AS x");
        assert_eq!(plain, question(&conn, &[], "SELECT 1 AS x", true));
        assert_ne!(ask("v (y) AS SELECT 1 AS x"), plain);
        assert_ne!(ask("v (y) AS SELECT 1 AS x"), ask(r#"v ("y AS (") AS SELECT 1 AS x"#));
        conn.execute_batch("DROP VIEW v").unwrap();
        assert_eq!(ask(r#""odd (AS) name" AS SELECT 1 AS x"#), plain);
    }

    #[test]
    fn only_the_name_of_the_database_makes_no_difference() {
        let conn = Connection::open_in_memory().unwrap();
        let ask = |sql: &str, new: bool| question(&conn, &["gremlin_release", "live"], sql, new);
        // How it's written in a rehearsal, and what DuckDB makes of it in production.
        let same = [
            ("SELECT live.raw.t.body.what FROM live.raw.t", "SELECT raw.t.body.what FROM raw.t"),
            ("SELECT gremlin_release.main.t.id, gremlin_release.t.id FROM t", "SELECT main.t.id, t.id FROM t"),
            ("SELECT live.main.plus(1), live.a.b.abs(), 'a'::live.main.mood", "SELECT main.plus(1), a.b.abs(), 'a'::main.mood"),
            ("SELECT live.live.a.abs(), live.live.a.b FROM odd", "SELECT live.a.abs(), live.a.b FROM odd"),
            ("SELECT * EXCLUDE (gremlin_release.main.t.id) FROM gremlin_release.main.t", "SELECT * EXCLUDE (live.main.t.id) FROM main.t"),
        ];
        for (new, made) in same {
            assert_eq!(ask(new, true), ask(made, false), "{new}");
        }
        let different = [
            ("SELECT live.a.b FROM odd", "SELECT live.a.b FROM odd"),
            ("SELECT live.a FROM t AS live", "SELECT a FROM t AS live"),
            ("SELECT live.raw.t.id FROM live.raw.t", "SELECT main.t.id FROM main.t"),
            ("SELECT * EXCLUDE (live.main.t.id) FROM live.main.t", "SELECT * EXCLUDE (live.main.t.nr) FROM main.t"),
            ("SELECT * FROM live.raw.t", "SELECT * FROM t"),
        ];
        for (new, made) in different {
            assert_ne!(ask(new, true), ask(made, false), "{new}");
        }
    }

    #[test]
    fn a_view_that_production_would_make_different_is_found_and_nothing_else() {
        let conn = Connection::open_in_memory().unwrap();
        for database in ["live", "gremlin_release", "other"] {
            let make = format!("ATTACH ':memory:' AS {database}; CREATE TABLE {database}.main.t AS SELECT i AS id FROM range(3) r(i)");
            conn.execute_batch(&make).unwrap();
        }
        let raw = "USE live; CREATE TABLE a AS SELECT 1 AS id; CREATE MACRO plus(x) AS x + 1; CREATE SCHEMA other; CREATE TABLE live.other.t AS SELECT 1 AS id;
            CREATE SCHEMA raw; CREATE MACRO raw.twice(x) AS x * 2;
            CREATE TABLE raw.events AS SELECT i AS id, {'what': 'w' || i, 'at': {'day': i}} AS body FROM range(3) r(i)";
        conn.execute_batch(raw).unwrap();
        // The columns and rows of the view in a rehearsal, and of the one that production gets.
        let same = |sql: &str| {
            let [here, there] = [RELEASE, "live"].map(|database| {
                stand_in(&conn, database).unwrap();
                let make = format!("CREATE OR REPLACE VIEW {database}.main.v AS {}", sql.replace(RELEASE, database));
                conn.execute_batch(&make).ok()?;
                table(&conn, &format!("SELECT v::VARCHAR FROM {database}.main.v AS v ORDER BY 1"), 1).ok()
            });
            assert!(here.is_some(), "{sql}");
            here == there
        };
        let functions = functions(&conn, "live").unwrap();
        let ask = |sql: &str| {
            let early = unclear(&conn, sql, "live", &["live", "gremlin_release", "other"]).or_else(|| nameless(&conn, sql, "live"));
            early.or_else(|| misread(&conn, sql, "live", &functions))
        };
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("x.csv").display().to_string();
        fs::write(&file, "id\n1\n").unwrap();

        let fine = [
            "SELECT live.raw.events.body.at.day, t.id FROM live.raw.events JOIN gremlin_release.main.t ON live.raw.events.id = gremlin_release.main.t.id",
            "WITH live AS (SELECT * FROM live.raw.events) SELECT live.id, live.id + 1, live.id.abs() AS pos, live.body.what, live.* FROM live",
            "SELECT live.main.plus(id) AS x, live.raw.twice(id) AS y FROM live.main.t WHERE id < (SELECT max(live.raw.events.id) FROM live.raw.events)",
            "SELECT q.live.a.b, other.main.t.id + 1 FROM (SELECT {'a': {'b': 1}} AS live) q, other.main.t",
            "SELECT * EXCLUDE (live.raw.events.id) FROM live.raw.events",
            // These names are left out in a rehearsal as well.
            "SELECT max(gremlin_release.main.t.id), (SELECT min(id) FROM gremlin_release.t) FROM gremlin_release.main.t",
            // Without that, DuckDB couldn't even read this one.
            "SELECT gremlin_release.t.id.abs() AS x, live.raw.events.id FROM gremlin_release.main.t, live.raw.events",
            &format!("SELECT gremlin_release.main.t.id FROM gremlin_release.main.t JOIN read_csv('{file}') x USING (id)"),
            // Nobody sees what some columns are called.
            "SELECT 1 AS \"live.sales.total\" WHERE 2 IN (SELECT max(live.raw.events.id) FROM live.raw.events)",
            "SELECT 1 AS x UNION ALL (SELECT live.raw.events.id + 1 FROM live.raw.events UNION ALL SELECT live.raw.events.id + 2 FROM live.raw.events)",
            "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + live.main.a.id FROM r, live.main.a WHERE n < 4) SELECT * FROM r",
            "SELECT * FROM (PIVOT live.raw.events ON id IN (1) USING count(*))",
            "SELECT to_json(q) AS x FROM (SELECT max(live.raw.events.id) FROM live.raw.events) AS q(m)",
            "WITH q(m, n) AS (SELECT max(live.raw.events.id), 1 FROM live.raw.events) SELECT to_json(q) AS x FROM q",
        ];
        for sql in fine {
            assert!(same(sql), "{sql}");
            assert_eq!(ask(sql), None, "{sql}");
        }
        let wrong = [
            (
                "SELECT live.a.b AS x FROM (SELECT {'a': {'b': 1}} AS live, {'b': 2} AS a) q WHERE EXISTS (SELECT 1 FROM live.main.a)",
                "says live.a.b. When DuckDB",
            ),
            ("SELECT live.a.abs() AS x FROM (SELECT {'a': -1} AS live, -2 AS a) q", "says live.a.abs. When"),
            // There's a schema that's called raw, but it has no function abs.
            ("SELECT live.raw.abs() AS x FROM (SELECT {'raw': -1} AS live, -2 AS raw) q", "says live.raw.abs. When"),
            ("SELECT (SELECT live.main.t.id FROM other.main.t LIMIT 1) AS x FROM live.main.t", "says live.main.t.id. When"),
            ("WITH live AS (SELECT {'a': 1} AS s) SELECT live.s.a FROM live, (SELECT {'a': 2} AS s) x", "says live.s.a. When"),
            // The first one is fine.
            (
                "SELECT live.raw.events.id, LIVE.a.b FROM live.raw.events, (SELECT {'a': {'b': 1}} AS live, {'b': 2} AS a) q",
                "says live.a.b. When",
            ),
            ("WITH t AS (SELECT 7 AS id) SELECT * FROM LIVE.t", "Make it live.main.t."),
            ("SELECT * FROM live.other.t", "reads from the schema other, but there's a database with that name too"),
            // DuckDB calls these columns after their text.
            ("SELECT max(live.raw.events.id) FROM live.raw.events", "so DuckDB calls it max(live.raw.events.id). That"),
            (
                "SELECT concat('\"', (SELECT max(id) FROM live.raw.events))",
                r#"calls it concat('"', (SELECT max(id) FROM live.raw.events)). That"#,
            ),
            ("SELECT to_json(r) AS x FROM (SELECT live.main.plus(1)) r", "calls it live.main.plus(1). That"),
            ("WITH x AS (SELECT live.raw.events.id + 1 FROM live.raw.events) SELECT * FROM x", "calls it (live.raw.events.id + 1). That"),
            (
                "SELECT 1 AS x UNION ALL BY NAME SELECT live.raw.events.id + 1 FROM live.raw.events",
                "calls it (live.raw.events.id + 1). That",
            ),
            // This list is too short for that column.
            (
                "SELECT to_json(q) AS x FROM (SELECT 1, max(live.raw.events.id) FROM live.raw.events) AS q(m)",
                "calls it max(live.raw.events.id). That",
            ),
            (
                "WITH q(m, n) AS (SELECT max(COLUMNS(*)), max(live.raw.events.id + 1) FROM live.raw.events) SELECT to_json(q) AS x FROM q",
                "calls it max((live.raw.events.id + 1)). That",
            ),
            (
                "SELECT to_json(q) AS x FROM (SELECT unnest({'a': 1, 'b': 2}), live.raw.events.id + 1 FROM live.raw.events) AS q(m, n)",
                "calls it (live.raw.events.id + 1). That",
            ),
            // In production, both have the same name. Then there's only one row.
            (
                r#"SELECT EXISTS (SELECT (SELECT max(id) FROM live.main.a) UNION BY NAME SELECT 1 AS "(SELECT max(id) FROM main.a)" OFFSET 1) AS x"#,
                "calls it (SELECT max(id) FROM live.main.a). That",
            ),
        ];
        for (sql, word) in wrong {
            assert!(!same(sql), "{sql}");
            let why = ask(sql).unwrap_or_default();
            assert!(why.contains(word), "{sql}: {why}");
        }
        // Nobody can tell for this one, because DuckDB can't write down what it does with a file.
        assert!(ask(&format!("SELECT live.main.t.id FROM live.main.t JOIN read_csv('{file}') x USING (id)")).is_some());
        // And this one only works as long as there's nothing else with that name.
        assert!(ask("SELECT live.plus(1) AS x").unwrap().contains("Make it live.main.plus."));
    }

    #[test]
    fn reading_a_large_file_can_be_stopped() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("large");
        fs::write(&file, "x").unwrap();
        let shifts = crate::floor::Shifts::default();
        let shift = shifts.start(crate::floor::Purpose::Release).unwrap();
        assert_eq!(hash_file(&file, &shift).unwrap(), hex(&Sha256::digest("x")));
        let stopping = std::thread::spawn(move || shifts.stop());
        while !shift.cancelled() {
            std::thread::yield_now();
        }
        assert!(hash_file(&file, &shift).unwrap_err().is::<crate::floor::Stopped>());
        drop(shift);
        assert!(stopping.join().unwrap());
    }

    #[test]
    fn a_very_long_query_is_read_like_any_other() {
        let conn = Connection::open_in_memory().unwrap();
        let ask = |sql: &str| question(&conn, &["gremlin_release", "live"], sql, true);
        for size in [10, 60, 200] {
            let query = |table: &str, last: &str| format!("SELECT {}'{last}' AS x FROM {table}", "a || ".repeat(size));
            let (one, two) = (query("live.main.t", "live.b"), query("gremlin_release.main.t", "live.b"));
            assert_eq!(ask(&one), ask(&two), "{size}");
            assert_ne!(ask(&one), ask(&query("live.main.t", "b")), "{size}");
            assert_ne!(ask(&one), ask(&query("live.other.t", "live.b")), "{size}");
            assert_eq!(tables_in(&mut parse(&conn, &one).unwrap()), [["live", "main", "t"]]);
            assert!(needs_name(&conn, &one, "live").is_some());
            assert_eq!(needs_name(&conn, &query("live.main.t", "b"), "live"), None);
        }
        // DuckDB can't read this at all, but the names are still only names outside of a value.
        assert_eq!(ask("SELECT FROM FROM live.t, 'live.t', gremlin_release.u"), ask("SELECT FROM FROM t, 'live.t', u"));
        assert_ne!(ask("SELECT FROM FROM live.t, 'live.t'"), ask("SELECT FROM FROM live.t, 't'"));
    }

    #[test]
    fn views_from_an_older_duckdb_are_put_back_in_the_right_order() {
        // Before version 2, DuckDB wrote down the name of the database as well.
        let view = |name: &str, query: &str| {
            let statements = vec![format!("CREATE VIEW {name} AS {query};")];
            Step { relation: Relation::table("live", "main", name), before: None, goal: Goal::View { statements, shape: None } }
        };
        let views = [
            view("four", "SELECT * FROM LIVE.main.three"),
            view("three", "SELECT * FROM live.two"),
            view("two", "SELECT * FROM main.one"),
            view("one", "SELECT * FROM live.other.one"),
        ];
        let sorted = in_order(&Connection::open_in_memory().unwrap(), views.iter().collect());
        let names: Vec<&str> = sorted.iter().map(|step| step.relation.name.as_str()).collect();
        assert_eq!(names, ["one", "two", "three", "four"]);
    }
}
