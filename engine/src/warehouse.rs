//! DuckDB: Gremlin's own workshop database, plus read-only access to the user's data.

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, mpsc},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use duckdb::{Config, Connection, OptionalExt};
use serde::Serialize;

use crate::{
    jinja::{Relation, quote_ident, quote_text},
    project::{CONTROL, Kind, NOTEBOOK, Node, TRIAL, WORKSHOP},
};

/// Looking at data must never tie up the machine for long.
const LOOK_LIMIT: Duration = Duration::from_secs(15);
/// Cells are cut to this many characters before they leave the database.
const CELL_LIMIT: usize = 400;
/// The files of the throwaway databases.
const THROWAWAY: [&str; 2] = ["trial-1.duckdb", "trial-2.duckdb"];

pub struct Warehouse {
    root: PathBuf,
    base: Mutex<Connection>,
    gate: Mutex<Gate>,
}

struct Gate {
    conn: Connection,
    users: usize,
    /// What the current leases asked for.
    databases: Vec<(String, PathBuf)>,
    attached: Vec<String>,
    errors: HashMap<String, String>,
}

/// While a lease is alive, the user's databases are attached read-only. In between they are let
/// go, because an open DuckDB file would stop the user's own dbt from writing to it.
pub struct Lease<'a> {
    warehouse: &'a Warehouse,
    pub errors: HashMap<String, String>,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut gate = lock(&self.warehouse.gate);
        gate.users -= 1;
        if gate.users == 0 {
            for alias in std::mem::take(&mut gate.attached) {
                let _ = gate.conn.execute_batch(&format!("DETACH {}", quote_ident(&alias)));
            }
        }
    }
}

/// Two databases to break things in. They are gone when this is.
pub struct Arena<'a> {
    folder: PathBuf,
    warehouse: &'a Warehouse,
}

impl Arena<'_> {
    /// Sets what was built so far apart as the good version, and starts again with an empty trial.
    pub fn keep_as_control(&self) -> Result<()> {
        let conn = self.warehouse.connect()?;
        let [good, next] = THROWAWAY.map(|name| quote_text(&self.folder.join(name).to_string_lossy()));
        conn.execute_batch(&format!("DETACH {TRIAL}; ATTACH {good} AS {CONTROL} (READ_ONLY); ATTACH {next} AS {TRIAL}")).map_err(tidy_error)
    }
}

impl Drop for Arena<'_> {
    fn drop(&mut self) {
        if let Ok(conn) = self.warehouse.connect() {
            for name in [TRIAL, CONTROL] {
                let _ = conn.execute_batch(&format!("DETACH DATABASE IF EXISTS {name}"));
            }
        }
        sweep(&self.folder);
    }
}

/// Removes what a trial left behind. This removes a link itself, never what it points at.
fn sweep(folder: &Path) {
    for name in THROWAWAY {
        for end in ["", ".wal"] {
            let _ = fs::remove_file(folder.join(format!("{name}{end}")));
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Column {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Clone, Serialize)]
pub struct Rows {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Option<String>>>,
    /// True when there are more rows than were asked for.
    pub more: bool,
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Warehouse {
    pub fn open(root: &Path) -> Result<Self> {
        let folder = root.join(".gremlin");
        let file = folder.join(format!("{WORKSHOP}.duckdb"));
        let ignore = folder.join(".gitignore");
        refuse_link(&folder)?;
        fs::create_dir_all(&folder).with_context(|| format!("Can't create {}", folder.display()))?;
        // Everything in here, because DuckDB also writes to files next to the database.
        for entry in fs::read_dir(&folder)? {
            refuse_link(&entry?.path())?;
        }
        // The workshop holds copies of real data: keep it private and out of git.
        #[cfg(unix)]
        fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        if !fs::read(&ignore).is_ok_and(|text| text == b"*\n") {
            // First written next to it, so there's never a moment without one.
            let fresh = folder.join(".gitignore.new");
            let _ = fs::remove_file(&fresh);
            let file = fs::OpenOptions::new().write(true).create_new(true).open(&fresh);
            let written = file.and_then(|mut file| file.write_all(b"*\n")).and_then(|()| fs::rename(&fresh, &ignore));
            written.with_context(|| format!("Can't create {}", ignore.display()))?;
        }

        let config = Config::default()
            .enable_autoload_extension(false)?
            .with("autoinstall_known_extensions", "false")?
            .with("allow_community_extensions", "false")?;
        let conn = Connection::open_with_flags(file, config).map_err(|e| {
            let text = e.to_string();
            if text.contains("lock") {
                anyhow!("Another Gremlin already has this project open. Close it first.")
            } else {
                anyhow!("Can't open Gremlin's workshop database: {text}")
            }
        })?;
        // From a trial that was cut short. Only now, because this Gremlin is the only one in here.
        sweep(&folder);
        let gate = Gate { conn: conn.try_clone()?, users: 0, databases: Vec::new(), attached: Vec::new(), errors: HashMap::new() };
        Ok(Self { root: root.into(), base: Mutex::new(conn), gate: Mutex::new(gate) })
    }

    pub fn connect(&self) -> Result<Connection> {
        let conn = lock(&self.base).try_clone()?;
        // Paths in the project, such as 'raw/trips.csv', are relative to its folder.
        conn.execute_batch(&format!("SET file_search_path = {}", quote_text(&self.root.to_string_lossy())))?;
        Ok(conn)
    }

    pub fn lease(&self, databases: &[(String, PathBuf)]) -> Lease<'_> {
        let mut gate = lock(&self.gate);
        // After an edit to profiles.yml, someone may still be looking at the old databases.
        while gate.users > 0 && gate.databases != databases {
            drop(gate);
            thread::sleep(Duration::from_millis(20));
            gate = lock(&self.gate);
        }
        if gate.users == 0 {
            gate.databases = databases.to_vec();
            gate.errors.clear();
            for (alias, path) in databases {
                let sql = format!("ATTACH {} AS {} (READ_ONLY)", quote_text(&path.to_string_lossy()), quote_ident(alias));
                let result = if path.exists() {
                    gate.conn.execute_batch(&sql).map_err(|e| tidy(&e.to_string()))
                } else {
                    Err(format!("{} doesn't exist", path.display()))
                };
                match result {
                    Ok(()) => gate.attached.push(alias.clone()),
                    Err(why) => {
                        gate.errors.insert(alias.clone(), why);
                    }
                }
            }
        }
        gate.users += 1;
        Lease { warehouse: self, errors: gate.errors.clone() }
    }

    /// Makes room for a trial. Only one can be open at a time.
    pub fn arena(&self) -> Result<Arena<'_>> {
        let folder = self.root.join(".gremlin");
        sweep(&folder);
        let first = quote_text(&folder.join(THROWAWAY[0]).to_string_lossy());
        self.connect()?.execute_batch(&format!("ATTACH {first} AS {TRIAL}")).map_err(tidy_error)?;
        Ok(Arena { folder, warehouse: self })
    }

    pub fn load_state(&self) -> Option<String> {
        let conn = self.connect().ok()?;
        conn.query_row(&format!("SELECT json FROM {WORKSHOP}.{NOTEBOOK}.state"), [], |r| r.get(0)).ok()
    }

    pub fn save_state(&self, json: &str) -> Result<()> {
        let conn = self.connect()?;
        in_transaction(&conn, || {
            conn.execute_batch(&format!(
                "CREATE SCHEMA IF NOT EXISTS {WORKSHOP}.{NOTEBOOK};
                 CREATE TABLE IF NOT EXISTS {WORKSHOP}.{NOTEBOOK}.state (json VARCHAR);
                 DELETE FROM {WORKSHOP}.{NOTEBOOK}.state;"
            ))?;
            conn.execute(&format!("INSERT INTO {WORKSHOP}.{NOTEBOOK}.state VALUES (?)"), [json])?;
            Ok(())
        })
    }
}

/// Builds one node and returns how many rows came out.
pub fn build(conn: &Connection, node: &Node, full_refresh: bool) -> Result<u64> {
    let relation = node.relation.as_ref().context("This node has no table")?;
    let place = &relation.sql;
    match node.kind {
        Kind::Source | Kind::Exposure => count(conn, place),
        Kind::Ephemeral => count(conn, &format!("({}\n)", node.compiled)),
        Kind::View => replace(conn, relation, "VIEW", &format!("CREATE OR REPLACE VIEW {place} AS ({}\n)", node.compiled)),
        Kind::Table => replace(conn, relation, "BASE TABLE", &format!("CREATE OR REPLACE TABLE {place} AS ({}\n)", node.compiled)),
        Kind::Seed => replace(conn, relation, "BASE TABLE", &format!("CREATE OR REPLACE TABLE {place} AS {}", seed_query(conn, node)?))
            .map_err(|e| anyhow!("{e}\nIf dbt takes a column for something it isn't, set column_types for this seed.")),
        Kind::Incremental => {
            // A model can protect its history with full_refresh: false.
            let full_refresh = node.config.get("full_refresh").and_then(|f| f.as_bool()).unwrap_or(full_refresh);
            let exists = table_type(conn, relation)?.as_deref() == Some("BASE TABLE");
            match &node.compiled_next {
                Some(sql) if exists && !full_refresh => add_rows(conn, node, place, sql.as_ref().map_err(|why| anyhow!(why.clone()))?),
                _ => replace(conn, relation, "BASE TABLE", &format!("CREATE OR REPLACE TABLE {place} AS ({}\n)", node.compiled)),
            }
        }
    }
}

/// Reads a seed file, guessing column types by the same rules as dbt.
fn seed_query(conn: &Connection, node: &Node) -> Result<String> {
    let delimiter = node.config.get("delimiter").and_then(|d| d.as_str()).unwrap_or(",");
    let file = format!(
        "read_csv({}, header = true, all_varchar = true, quote = '\"', escape = '\"', delim = {})",
        quote_text(&node.path.to_string_lossy()),
        quote_text(delimiter)
    );
    let names = column_names(conn, &file)?;
    let chosen = |name: &str| {
        let types = node.config.get("column_types")?.as_object()?;
        types.iter().find(|(column, _)| column.eq_ignore_ascii_case(name))?.1.as_str()
    };
    let value = |name: &str| {
        let name = quote_ident(name);
        format!("CASE WHEN lower(trim({name})) IN ('', 'null') THEN NULL ELSE {name} END")
    };
    let guesses = names.iter().map(|name| {
        let known = format!("SELECT {} AS v FROM seed", value(name));
        format!("(SELECT {GUESS} FROM (SELECT v, {NUMBER} AS n FROM ({known}) WHERE v IS NOT NULL))")
    });
    let types = conn
        .prepare(&format!("WITH seed AS MATERIALIZED (SELECT * FROM {file}) SELECT unnest([{}])", guesses.collect::<Vec<_>>().join(", ")))
        .map_err(tidy_error)?
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(tidy_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(tidy_error)?;
    let columns = names.iter().zip(&types).map(|(name, guess)| {
        let value = value(name);
        let value = match (chosen(name), guess.as_str()) {
            (Some(kind), _) => format!("CAST({value} AS {kind})"),
            // By way of a decimal, so that 1e3 also works.
            (None, "INTEGER") => format!("CAST(CAST({value} AS DECIMAL(38, 0)) AS INTEGER)"),
            (None, _) => format!("CAST({value} AS {guess})"),
        };
        format!("{value} AS {}", quote_ident(name))
    });
    Ok(format!("SELECT {} FROM {file}", columns.collect::<Vec<_>>().join(", ")))
}

/// What dbt sees when it looks for numbers: without percent signs, currencies and separators. The
/// text itself is what gets loaded, so "5%" is taken for a number and then refused, there and here.
const NUMBER: &str = r"replace(replace(regexp_replace(trim(trim(trim(v), '%'), '$¢£¥€₡₤₦₩₪₫₭₮₱฿៛﷼؋ƒ'),
    '^-[$¢£¥€₡₤₦₩₪₫₭₮₱฿៛﷼؋ƒ]+', '-'), ',', ''), '_', '')";

/// Whole numbers are always INTEGER in dbt. It fails when one doesn't fit, so this does too. A number
/// is whole when its digits end in at least as many zeros as there are places behind the dot.
const GUESS: &str = r"CASE
    WHEN count(v) = 0 THEN 'INTEGER'
    WHEN bool_and(regexp_full_match(n, '[+-]?((\d+\.?\d*|\.\d+)([eE][+-]?\d+)?|(?i:nan|inf|infinity))')) THEN
        CASE WHEN bool_and(length(regexp_extract(n, '\.(\d*)', 1))
            - coalesce(TRY_CAST(replace(regexp_extract(n, '[eE]([+-]?\d+)$', 1), '+', '') AS INTEGER), 0)
            <= length(regexp_extract(regexp_replace(regexp_replace(n, '[eE].*$', ''), '\D', '', 'g'), '0*$'))
            OR NOT regexp_matches(regexp_replace(n, '[eE].*$', ''), '[1-9]')) THEN 'INTEGER' ELSE 'DOUBLE' END
    WHEN bool_and(regexp_full_match(v, '\d{4}-\d{2}-\d{2}') AND TRY_CAST(v AS DATE) IS NOT NULL) THEN 'DATE'
    WHEN bool_and(regexp_full_match(v, '\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}.*)?') AND TRY_CAST(v AS TIMESTAMP) IS NOT NULL) THEN 'TIMESTAMP'
    WHEN bool_and(lower(v) IN ('true', 'false')) THEN 'BOOLEAN'
    ELSE 'VARCHAR' END";

pub fn count(conn: &Connection, from: &str) -> Result<u64> {
    conn.query_row(&format!("SELECT count(*) FROM {from}"), [], |r| r.get(0)).map_err(tidy_error)
}

pub fn table_type(conn: &Connection, relation: &Relation) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT table_type FROM information_schema.tables
             WHERE lower(table_catalog) = lower(?) AND lower(table_schema) = lower(?) AND lower(table_name) = lower(?)",
            [&relation.database, &relation.schema, &relation.name],
            |r| r.get(0),
        )
        .optional()?)
}

/// Swaps in the new version in one step: if anything fails, the old one is still there.
pub fn replace(conn: &Connection, relation: &Relation, wanted: &str, sql: &str) -> Result<u64> {
    in_transaction(conn, || {
        // DuckDB won't replace a table with a view or the other way around.
        match table_type(conn, relation)?.as_deref() {
            Some("VIEW") if wanted != "VIEW" => conn.execute_batch(&format!("DROP VIEW {}", relation.sql))?,
            Some("BASE TABLE") if wanted == "VIEW" => conn.execute_batch(&format!("DROP TABLE {}", relation.sql))?,
            _ => {}
        }
        conn.execute_batch(sql).map_err(tidy_error)?;
        // A view doesn't run until someone reads it. Counting finds most of what's wrong with it.
        count(conn, &relation.sql)
    })
}

/// A later run of an incremental model, with the same statements as dbt-duckdb. Keys aren't quoted
/// there either, so a key that dbt trips over fails here too.
fn add_rows(conn: &Connection, node: &Node, place: &str, sql: &str) -> Result<u64> {
    let strategy = node.config.get("incremental_strategy").and_then(|s| s.as_str()).unwrap_or_default();
    let (keys, several): (Vec<&str>, bool) = match node.config.get("unique_key") {
        Some(serde_json::Value::String(key)) => (vec![key], false),
        Some(serde_json::Value::Array(keys)) => (keys.iter().filter_map(|k| k.as_str()).collect(), true),
        _ => (Vec::new(), false),
    };
    in_transaction(conn, || {
        conn.execute_batch(&format!("CREATE OR REPLACE TEMP TABLE gremlin_new_rows AS ({sql}\n)")).map_err(tidy_error)?;
        let columns = column_names(conn, place)?;
        if strategy == "merge" {
            merge(conn, place, &keys, &columns)?;
        } else {
            if strategy != "append" && !keys.is_empty() {
                delete_matches(conn, place, &keys, several)?;
            }
            // As in dbt, the table keeps its columns. New ones only appear after a rebuild from scratch.
            let columns = columns.iter().map(|name| quote_ident(name)).collect::<Vec<_>>().join(", ");
            conn.execute_batch(&format!("INSERT INTO {place} ({columns}) SELECT {columns} FROM gremlin_new_rows")).map_err(tidy_error)?;
        }
        conn.execute_batch("DROP TABLE gremlin_new_rows")?;
        count(conn, place)
    })
}

fn delete_matches(conn: &Connection, place: &str, keys: &[&str], several: bool) -> Result<()> {
    if several {
        let same = keys.iter().map(|key| format!("new_row.{key} = old_row.{key}")).collect::<Vec<_>>().join(" AND ");
        let sql = format!("DELETE FROM {place} AS old_row WHERE EXISTS (SELECT 1 FROM gremlin_new_rows AS new_row WHERE {same})");
        return conn.execute_batch(&sql).map_err(tidy_error);
    }
    let key = keys[0];
    // Without this, a key that the new rows don't have would be looked up in the old table instead,
    // where it matches every row and deletes them all. This is the one place where dbt goes on.
    conn.prepare(&format!("SELECT ({key}) FROM gremlin_new_rows"))
        .map_err(|e| anyhow!("The unique_key doesn't work on the new rows. {}", tidy(&e.to_string())))?;
    conn.execute_batch(&format!("DELETE FROM {place} WHERE ({key}) IN (SELECT ({key}) FROM gremlin_new_rows)")).map_err(tidy_error)
}

/// Unlike delete+insert, this updates every row that has the key.
fn merge(conn: &Connection, place: &str, keys: &[&str], columns: &[String]) -> Result<()> {
    let same = match keys {
        [] => "FALSE".to_string(),
        keys => keys.iter().map(|key| format!("new_row.{key} = old_row.{key}")).collect::<Vec<_>>().join(" AND "),
    };
    let new = column_names(conn, "gremlin_new_rows")?;
    let shared: Vec<String> =
        new.iter().filter(|name| columns.iter().any(|c| c.eq_ignore_ascii_case(name))).map(|name| quote_ident(name)).collect();
    let set = shared.iter().map(|name| format!("{name} = new_row.{name}")).collect::<Vec<_>>().join(", ");
    let values = shared.iter().map(|name| format!("new_row.{name}")).collect::<Vec<_>>().join(", ");
    conn.execute_batch(&format!(
        "MERGE INTO {place} AS old_row USING gremlin_new_rows AS new_row ON ({same})
         WHEN MATCHED THEN UPDATE SET {set}
         WHEN NOT MATCHED THEN INSERT ({}) VALUES ({values})",
        shared.join(", ")
    ))
    .map_err(tidy_error)
}

fn column_names(conn: &Connection, from: &str) -> Result<Vec<String>> {
    Ok(columns(conn, from)?.into_iter().map(|column| column.name).collect())
}

/// A downloaded project could point at files that have nothing to do with it, either with a symbolic
/// link or with a second name for the same file.
fn refuse_link(path: &Path) -> Result<()> {
    let Ok(about) = fs::symlink_metadata(path) else { return Ok(()) };
    #[cfg(unix)]
    let shared = about.is_file() && std::os::unix::fs::MetadataExt::nlink(&about) > 1;
    #[cfg(not(unix))]
    let shared = false;
    if about.is_symlink() || shared {
        bail!("{} is a link to somewhere else. Remove it first.", path.display());
    }
    // Reading from a pipe, for example, would wait forever.
    if !about.is_file() && !about.is_dir() {
        bail!("{} isn't a normal file. Remove it first.", path.display());
    }
    Ok(())
}

fn in_transaction<T>(conn: &Connection, work: impl FnOnce() -> Result<T>) -> Result<T> {
    conn.execute_batch("BEGIN")?;
    let result = work().and_then(|value| conn.execute_batch("COMMIT").map(|()| value).map_err(tidy_error));
    if result.is_err() {
        let _ = conn.execute_batch("ROLLBACK");
    }
    result
}

pub fn failures(conn: &Connection, sql: &str) -> Result<u64> {
    count(conn, &format!("({sql}\n)"))
}

pub fn columns(conn: &Connection, from: &str) -> Result<Vec<Column>> {
    let mut describe = conn.prepare(&format!("DESCRIBE SELECT * FROM {from}")).map_err(tidy_error)?;
    let columns = describe.query_map([], |r| Ok(Column { name: r.get(0)?, kind: r.get(1)? })).map_err(tidy_error)?;
    columns.collect::<Result<Vec<_>, _>>().map_err(tidy_error)
}

/// The first rows of a table, or of a query in brackets.
pub fn look(conn: &Connection, from: &str, limit: usize) -> Result<Rows> {
    within_limit(conn, || {
        let columns = columns(conn, from)?;
        let sql = format!("SELECT left(COLUMNS(*)::VARCHAR, {CELL_LIMIT}) FROM {from} LIMIT {}", limit + 1);
        let mut rows = table(conn, &sql, columns.len())?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        Ok(Rows { columns, rows, more })
    })
}

/// Type, range, distinct values and share of empty values for every column.
pub fn profile(conn: &Connection, from: &str) -> Result<Vec<Vec<Option<String>>>> {
    within_limit(conn, || {
        let sql = format!(
            "SELECT column_name, column_type, left(min::VARCHAR, 80), left(max::VARCHAR, 80), approx_unique::VARCHAR, null_percentage::VARCHAR
             FROM (SUMMARIZE SELECT * FROM {from})"
        );
        table(conn, &sql, 6)
    })
}

pub fn table(conn: &Connection, sql: &str, width: usize) -> Result<Vec<Vec<Option<String>>>> {
    let mut statement = conn.prepare(sql).map_err(tidy_error)?;
    let rows = statement
        .query_map([], |r| (0..width).map(|i| r.get::<_, Option<String>>(i)).collect::<Result<Vec<_>, _>>())
        .map_err(tidy_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(tidy_error)?;
    Ok(rows)
}

pub fn within_limit<T>(conn: &Connection, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let handle = conn.interrupt_handle();
    let (done, waiting) = mpsc::channel::<()>();
    let timer = thread::spawn(move || {
        let late = waiting.recv_timeout(LOOK_LIMIT) == Err(mpsc::RecvTimeoutError::Timeout);
        if late {
            handle.interrupt();
        }
        late
    });
    let result = work();
    drop(done);
    if timer.join().unwrap_or(false) && result.is_err() {
        bail!(
            "This took longer than {} seconds, so Gremlin stopped it. Building it as a table makes it quick to look at.",
            LOOK_LIMIT.as_secs()
        );
    }
    result
}

pub fn tidy_error(error: duckdb::Error) -> anyhow::Error {
    anyhow!(tidy(&error.to_string()))
}

/// DuckDB repeats itself in some errors. Keep the message and the line it points at.
fn tidy(text: &str) -> String {
    text.trim().replace("\n\n", "\n")
}
