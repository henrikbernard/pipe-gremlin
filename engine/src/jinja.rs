//! The dbt flavour of Jinja: ref(), source(), config(), var() and project macros.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt,
    sync::{Arc, Mutex, MutexGuard},
};

use minijinja::{
    Environment, Error, ErrorKind, State, UndefinedBehavior,
    value::{Enumerator, Kwargs, Object, Rest, Value, ValueOrKwargs},
};
use serde_json::{Map, Value as Json};

use crate::{pipeline::Settings, process::Surroundings, project::Profile};

/// Enough for very large generated models, but an endless loop still stops.
const FUEL: u64 = 20_000_000;
/// Every macro call has its own fuel, so the number of calls is limited as well.
const MAX_CALLS: u32 = 200_000;
const MAX_DEPTH: u32 = 40;
/// Project macros are stored under this prefix. The plain name belongs to a `ProjectMacro`.
const PREFIX: &str = "gremlin_macro__";

const BUILTIN_CHECKS: &str = r#"
{%- macro test_not_null(model, column_name) -%}
select * from {{ model }} where {{ column_name }} is null
{%- endmacro -%}
{%- macro test_unique(model, column_name) -%}
select {{ column_name }} as unique_field, count(*) as n_records
from {{ model }}
where {{ column_name }} is not null
group by {{ column_name }}
having count(*) > 1
{%- endmacro -%}
{%- macro test_accepted_values(model, column_name, values, quote=true) -%}
select {{ column_name }} as value_field, count(*) as n_records
from {{ model }}
group by {{ column_name }}
having {{ column_name }} not in (
  {%- for v in values %}{% if quote %}'{{ v | string | replace("'", "''") }}'{% else %}{{ v }}{% endif %}{% if not loop.last %}, {% endif %}{% endfor -%}
)
{%- endmacro -%}
{%- macro test_relationships(model, column_name, to, field) -%}
with child as (select * from {{ model }} where {{ column_name }} is not null)
select child.*
from child
left join {{ to }} as parent on child.{{ column_name }} = parent.{{ field }}
where parent.{{ field }} is null
{%- endmacro -%}
"#;
const BUILTIN_CHECK_NAMES: [&str; 4] = ["test_not_null", "test_unique", "test_accepted_values", "test_relationships"];

/// What a piece of Jinja asked for while it rendered.
#[derive(Default, Debug, Clone)]
pub struct Seen {
    pub refs: Vec<String>,
    pub sources: Vec<(String, String)>,
    pub config: Map<String, Json>,
}

/// How every message about something that dbt can do and Gremlin can't (yet) ends.
/// Has a no-break space, so a project's own message that happens to say the same isn't taken for this.
pub const NOT_YET: &str = "supported\u{a0}yet";

#[derive(Debug, Clone)]
pub struct Relation {
    pub database: String,
    pub schema: String,
    pub name: String,
    /// What gets written into the SQL.
    pub sql: String,
}

impl Relation {
    pub fn table(database: &str, schema: &str, name: &str) -> Self {
        let sql = [database, schema, name].map(quote_ident).join(".");
        Self { database: database.into(), schema: schema.into(), name: name.into(), sql }
    }
}

impl Object for Relation {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        Some(Value::from(match key.as_str()? {
            "database" => self.database.clone(),
            "schema" => self.schema.clone(),
            "name" | "identifier" | "table" => self.name.clone(),
            _ => return None,
        }))
    }
    fn is_true(self: &Arc<Self>) -> bool {
        true
    }
    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sql)
    }
}

#[derive(Default)]
struct Scope {
    /// False while we only want to learn what a file depends on.
    executing: bool,
    incremental: bool,
    seen: Seen,
    /// The first thing the text asked for that Gremlin doesn't have.
    unsupported: Option<String>,
    settings: Map<String, Json>,
    refs: HashMap<String, Relation>,
    sources: HashMap<(String, String), Relation>,
}

type Shared = Arc<Mutex<Scope>>;

fn lock(scope: &Shared) -> MutexGuard<'_, Scope> {
    scope.lock().unwrap_or_else(|e| e.into_inner())
}

fn from_json(json: &Json) -> Value {
    match json {
        Json::Null => Value::from(()),
        Json::Bool(b) => Value::from(*b),
        Json::Number(n) => n.as_i64().map(Value::from).unwrap_or_else(|| Value::from(n.as_f64())),
        Json::String(s) => Value::from(s.as_str()),
        Json::Array(list) => Value::from(list.iter().map(from_json).collect::<Vec<_>>()),
        Json::Object(map) => Value::from_pairs(map.iter().map(|(k, v)| (k.as_str(), from_json(v)))),
    }
}

fn fail(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidOperation, message.into())
}

#[derive(Debug)]
struct ConfigObject(Shared);

impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Scope")
    }
}

impl Object for ConfigObject {
    fn call(self: &Arc<Self>, _: &mut State<'_, '_>, args: &[Value]) -> Result<Value, Error> {
        let (kwargs,): (Kwargs,) = minijinja::value::from_args(args)?;
        let mut scope = lock(&self.0);
        for key in kwargs.args() {
            let value: Value = kwargs.peek(key)?;
            let json = serde_json::to_value(&value).map_err(|e| fail(format!("config({key}=…): {e}")))?;
            scope.seen.config.insert(key.to_string(), json);
        }
        Ok(Value::from(""))
    }
    fn call_method(self: &Arc<Self>, _: &mut State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        if !matches!(method, "get" | "require") {
            return Err(fail(format!("config.{method}() isn't {NOT_YET}")));
        }
        let (key, rest, named): (String, Rest<Value>, Kwargs) = minijinja::value::from_args(args)?;
        let default = default_of(&rest, &named)?;
        let scope = lock(&self.0);
        match scope.seen.config.get(&key).or_else(|| scope.settings.get(&key)) {
            Some(value) => Ok(from_json(value)),
            None if method == "require" && scope.executing => Err(fail(format!("config '{key}' is required"))),
            None => Ok(default.unwrap_or(Value::from(()))),
        }
    }
}

/// The fallback of var() and friends: the second argument, or default=…, and none counts as one.
fn default_of(rest: &[Value], named: &Kwargs) -> Result<Option<Value>, Error> {
    match rest.first() {
        Some(value) => Ok(Some(value.clone())),
        None if named.has("default") => named.get("default").map(Some),
        None => Ok(None),
    }
}

/// What env_var() is about: a setting, and what it is when nobody set it. Both can also have their name in front.
fn setting_of(name: Option<String>, rest: &[Value], named: &Kwargs) -> Result<(String, Option<Value>), Error> {
    Ok((name.map_or_else(|| named.get("var"), Ok)?, default_of(rest, named)?))
}

/// Objects that exist in dbt but need a live warehouse session.
#[derive(Debug)]
struct Unsupported(&'static str, Shared);

impl Object for Unsupported {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        // An unknown value counts as false in an "if", which would quietly pick the wrong SQL.
        lock(&self.1).unsupported.get_or_insert(format!("{}.{key} isn't {NOT_YET}", self.0));
        None
    }
    fn call_method(self: &Arc<Self>, _: &mut State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        if self.0 == "exceptions" {
            let text = args.first().map(|v| v.to_string()).unwrap_or_default();
            return if method == "warn" { Ok(Value::from("")) } else { Err(fail(text)) };
        }
        Err(fail(format!("{}.{method}() isn't {NOT_YET}", self.0)))
    }
}

thread_local! {
    /// What a macro handed to return(), on its way to whoever called that macro.
    static RETURNED: RefCell<Option<Value>> = const { RefCell::new(None) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

/// A macro from the project. In dbt, return() ends a macro on the spot and keeps lists and numbers
/// what they are. Templates can't do that by themselves, so return() raises an error that stops here.
#[derive(Debug)]
struct ProjectMacro(String);

impl Object for ProjectMacro {
    fn call(self: &Arc<Self>, state: &mut State<'_, '_>, args: &[Value]) -> Result<Value, Error> {
        let (depth, calls) = (DEPTH.get(), CALLS.get());
        if depth >= MAX_DEPTH || calls >= MAX_CALLS {
            return Err(fail(format!("{}() never seems to finish", self.0)));
        }
        DEPTH.set(depth + 1);
        CALLS.set(calls + 1);
        let name = format!("{PREFIX}{}", self.0);
        let result = state
            .env()
            .get_template("__macros")
            .and_then(|template| template.render_captured(()))
            .and_then(|mut module| module.with_state_mut(|inside| inside.call_macro(&name, args)));
        DEPTH.set(depth);
        match result {
            Ok(text) => Ok(Value::from(text)),
            Err(error) => RETURNED.take().ok_or(error),
        }
    }
}

pub struct Jinja {
    env: Environment<'static>,
    scope: Shared,
    macros: BTreeSet<String>,
    prelude: String,
    target: Target,
}

#[derive(Clone)]
pub struct Target {
    name: String,
    schema: String,
    database: String,
    profile: String,
    threads: i64,
    path: String,
}

impl Target {
    pub fn new(profile: &Profile, database: &str) -> Self {
        let Profile { name, target, schema, threads, path, .. } = profile.clone();
        Self { name: target, schema, database: database.into(), profile: name, threads, path }
    }
}

/// The rest of what dbt knows about a target.
const LEFT_OUT: [&str; 10] = [
    "attach",
    "config_options",
    "disable_transactions",
    "extension_repositories",
    "extensions",
    "external_root",
    "filesystems",
    "plugins",
    "settings",
    "use_credential_provider",
];

#[derive(Debug)]
struct TargetObject(BTreeMap<&'static str, Value>, Shared);

impl Object for TargetObject {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let key = key.as_str()?;
        if LEFT_OUT.contains(&key) {
            lock(&self.1).unsupported.get_or_insert(format!("target.{key} isn't {NOT_YET}"));
        }
        self.0.get(key).cloned()
    }
    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.0.keys().map(|key| Value::from(*key)).collect())
    }
}

impl Jinja {
    pub fn new(project: &str, target: &Target, vars: Map<String, Json>) -> Self {
        let scope: Shared = Arc::default();
        let mut env = Environment::new();
        env.set_undefined_behavior(UndefinedBehavior::SemiStrict);
        env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
        env.set_fuel(Some(FUEL));

        let (s, own) = (scope.clone(), project.to_string());
        env.add_function("ref", move |first: String, second: Option<String>, kwargs: Kwargs| {
            if kwargs.has("v") || kwargs.has("version") {
                return Err(fail(format!("versioned models, ref(…, v=…), aren't {NOT_YET}")));
            }
            if second.is_some() && first != own {
                return Err(fail(format!("'{first}' is another project or a package, and those aren't {NOT_YET}")));
            }
            let name = second.unwrap_or(first);
            let mut scope = lock(&s);
            scope.seen.refs.push(name.clone());
            if !scope.executing {
                return Ok(Value::from_object(Relation::table("", "", &name)));
            }
            let found = scope.refs.get(&name).cloned();
            found.map(Value::from_object).ok_or_else(|| fail(format!("there is no model or seed called '{name}'")))
        });

        let s = scope.clone();
        env.add_function("source", move |source: String, table: String| {
            let mut scope = lock(&s);
            let key = (source, table);
            scope.seen.sources.push(key.clone());
            if !scope.executing {
                return Ok(Value::from_object(Relation::table("", &key.0, &key.1)));
            }
            let found = scope.sources.get(&key).cloned();
            found.map(Value::from_object).ok_or_else(|| fail(format!("there is no source called '{}.{}'", key.0, key.1)))
        });

        env.add_function("var", move |name: String, rest: Rest<Value>, named: Kwargs| match vars.get(&name) {
            Some(value) => Ok(from_json(value)),
            None => default_of(&rest, &named)?.ok_or_else(|| fail(format!("var '{name}' has no value in dbt_project.yml"))),
        });
        env.add_function("env_var", |name: Option<String>, rest: Rest<Value>, named: Kwargs| {
            let (name, default) = setting_of(name, &rest, &named)?;
            // Rendered SQL is shown on screen, so secrets stay in the profile, as in dbt.
            if name.starts_with("DBT_ENV_SECRET") {
                return Err(fail(format!("{name} is a secret and can only be used in profiles.yml")));
            }
            read_env(&name, default)
        });

        let s = scope.clone();
        env.add_function("is_incremental", move || lock(&s).incremental);
        env.add_function("log", |_: Value, _: Kwargs| "");
        env.add_function("print", |_: Value| "");
        env.add_function("return", |value: Value| -> Result<Value, Error> {
            if DEPTH.get() == 0 {
                return Err(fail("return() only works inside a macro"));
            }
            RETURNED.set(Some(value));
            Err(fail("return() was called"))
        });
        for name in ["run_query", "statement", "load_result"] {
            env.add_function(name, move |_: Rest<ValueOrKwargs>| -> Result<Value, Error> {
                Err(fail(format!("{name}() isn't {NOT_YET}")))
            });
        }

        env.add_global("config", Value::from_object(ConfigObject(scope.clone())));
        for name in ["adapter", "exceptions", "dbt", "graph", "modules"] {
            env.add_global(name, Value::from_object(Unsupported(name, scope.clone())));
        }
        env.add_global("project_name", project.to_string());
        env.add_template("__checks", BUILTIN_CHECKS).expect("built-in checks are valid Jinja");
        let mut jinja = Self { env, scope, macros: BTreeSet::new(), prelude: String::new(), target: target.clone() };
        jinja.rebuild_prelude();
        jinja.set_database(&target.database);
        jinja
    }

    /// What target.database means from here on.
    pub fn set_database(&mut self, database: &str) {
        self.target.database = database.into();
        let Target { name, schema, database, profile, threads, path } = self.target.clone();
        // Whatever the profile says, the SQL runs on DuckDB here.
        let texts = [
            ("name", name.clone()),
            ("target_name", name),
            ("schema", schema),
            ("database", database),
            ("type", "duckdb".into()),
            ("profile_name", profile),
            ("path", path),
        ];
        let mut values: BTreeMap<&'static str, Value> = texts.into_iter().map(|(key, text)| (key, Value::from(text))).collect();
        values.insert("threads", Value::from(threads));
        self.env.add_global("target", Value::from_object(TargetObject(values, self.scope.clone())));
    }

    /// Adds every macro file. Files that don't parse are returned with the reason.
    pub fn add_macros(&mut self, files: Vec<(String, String)>) -> Vec<(String, String)> {
        let (mut all, mut bad) = (String::new(), Vec::new());
        for (path, text) in files {
            let (text, names) = match macro_tags(&text) {
                Ok(read) => read,
                Err(why) => {
                    bad.push((path, why));
                    continue;
                }
            };
            match self.env.template_from_str(&text) {
                Ok(_) => {
                    all.push_str(&text);
                    all.push('\n');
                    self.macros.extend(names);
                }
                Err(e) => bad.push((path, explain(&e))),
            }
        }
        if let Err(e) = self.env.add_template_owned("__macros", all) {
            bad.push(("The macros folder".into(), explain(&e)));
            self.macros.clear();
        }
        for name in &self.macros {
            self.env.add_global(name.clone(), Value::from_object(ProjectMacro(name.clone())));
        }
        self.rebuild_prelude();
        bad
    }

    /// Imports go on the first line of every file, so reported line numbers stay right.
    fn rebuild_prelude(&mut self) {
        // A project may bring its own version of a built-in check.
        let names: Vec<_> = BUILTIN_CHECK_NAMES.into_iter().filter(|n| !self.macros.contains(*n)).collect();
        self.prelude = if names.is_empty() { String::new() } else { format!("{{% from '__checks' import {} %}}", names.join(", ")) };
    }

    pub fn has_macro(&self, name: &str) -> bool {
        self.macros.contains(name) || BUILTIN_CHECK_NAMES.contains(&name)
    }

    /// Whether this is one of dbt's own checks, and not the project's own version of it.
    pub fn is_builtin(&self, name: &str) -> bool {
        BUILTIN_CHECK_NAMES.contains(&name) && !self.macros.contains(name)
    }

    pub fn add_ref(&self, name: &str, relation: Relation) {
        lock(&self.scope).refs.insert(name.into(), relation);
    }

    pub fn add_source(&self, source: &str, table: &str, relation: Relation) {
        lock(&self.scope).sources.insert((source.into(), table.into()), relation);
    }

    /// First pass: find out what the file depends on and how it's configured.
    pub fn scan(&mut self, text: &str) -> (Seen, Option<String>) {
        self.env.add_global("this", Value::from_object(Relation::table("", "", "this")));
        self.env.add_global("execute", false);
        let result = self.render(text, false, false, Map::new());
        let mut seen = self.seen();
        let (mut refs, mut sources) = (HashSet::new(), HashSet::new());
        seen.refs.retain(|name| refs.insert(name.clone()));
        seen.sources.retain(|name| sources.insert(name.clone()));
        (seen, result.err())
    }

    /// What the last rendered text asked for.
    pub fn seen(&self) -> Seen {
        std::mem::take(&mut lock(&self.scope).seen)
    }

    /// Second pass: produce the SQL that runs.
    pub fn compile(&mut self, text: &str, this: &Relation, settings: Map<String, Json>, incremental: bool) -> Result<String, String> {
        self.env.add_global("this", Value::from_object(this.clone()));
        self.env.add_global("execute", true);
        self.render(text, true, incremental, settings)
    }

    /// Renders a value from a YAML file, such as "{{ target.schema }}_raw".
    pub fn text(&mut self, text: &str) -> Result<String, String> {
        if !text.contains("{{") && !text.contains("{%") {
            return Ok(text.into());
        }
        self.env.add_global("execute", true);
        self.render(text, true, false, Map::new())
    }

    fn render(&self, text: &str, executing: bool, incremental: bool, settings: Map<String, Json>) -> Result<String, String> {
        {
            let mut scope = lock(&self.scope);
            scope.executing = executing;
            scope.incremental = incremental;
            scope.settings = settings;
            scope.seen = Seen::default();
            scope.unsupported = None;
        }
        CALLS.set(0);
        RETURNED.set(None);
        let source = format!("{}{}", self.prelude, text);
        let result = self.env.render_str(&source, ());
        // Whatever goes wrong after that can be because of it.
        match lock(&self.scope).unsupported.take() {
            Some(why) => Err(why),
            None => result.map(|text| text.trim().to_string()).map_err(|e| explain(&e)),
        }
    }
}

pub fn read_env(name: &str, default: Option<Value>) -> Result<Value, Error> {
    std::env::var(name).ok().map(Value::from).or(default).ok_or_else(|| fail(format!("environment variable {name} isn't set")))
}

/// Renders profiles.yml values, where secrets are allowed. `file` has what's set in the project itself, for when the terminal
/// doesn't say.
pub fn render_profile_text(text: &str, file: &Settings) -> Result<String, String> {
    let file = file.clone();
    fill_in(text, move |name, default| match file.get(name) {
        Some(value) => Ok(value.into()),
        None => read_env(name, default),
    })
}

/// Renders a value in profiles.yml for a program that gets these settings. `unset` is for one that nobody set.
pub fn render_for(text: &str, around: &Surroundings, settings: &Settings, unset: &'static str) -> Result<String, String> {
    let (around, settings) = (around.clone(), settings.clone());
    fill_in(text, move |name, default| {
        let value = around.get(name).cloned().unwrap_or_else(|| settings.get(name));
        Ok(value.map(Value::from).or(default).unwrap_or_else(|| unset.into()))
    })
}

/// The settings that a value in profiles.yml asks for, also when it puts the name together itself.
pub fn asked_by(text: &str, file: &Settings) -> BTreeSet<String> {
    let (found, file) = (Arc::new(Mutex::new(asked(text))), file.clone());
    let all = found.clone();
    // One that isn't set doesn't stop this, because the next one can be.
    let look = move |name: &str, default: Option<Value>| {
        all.lock().unwrap_or_else(|e| e.into_inner()).insert(name.into());
        Ok(file.get(name).map(Value::from).or(default).unwrap_or_else(|| "".into()))
    };
    // What doesn't work out has still asked for something.
    let _ = fill_in(text, look);
    std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Whether a value needs nothing but settings. Whatever else dbt knows, such as the target, nobody knows here.
pub fn only_settings(text: &str) -> bool {
    let env = Environment::new();
    env.template_from_str(text).is_ok_and(|template| template.undeclared_variables(false).iter().all(|name| name == "env_var"))
}

/// Renders text that needs nothing but settings. `look` gets the name of each, and what it is when nobody set it.
fn fill_in(text: &str, look: impl Fn(&str, Option<Value>) -> Result<Value, Error> + Send + Sync + 'static) -> Result<String, String> {
    if !text.contains("{{") && !text.contains("{%") {
        return Ok(text.into());
    }
    let mut env = Environment::new();
    env.add_function("env_var", move |name: Option<String>, rest: Rest<Value>, named: Kwargs| {
        let (name, default) = setting_of(name, &rest, &named)?;
        look(&name, default)
    });
    // These say what kind of value it is. Here, everything is text.
    for name in ["as_number", "as_bool", "as_native", "as_text"] {
        env.add_filter(name, |value: Value| value);
    }
    env.render_str(text, ()).map_err(|e| explain(&e))
}

/// The settings that this code asks for by name.
pub fn asked(code: &str) -> BTreeSet<String> {
    let name = |rest: &str| {
        let rest = rest.trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        let (name, rest) = rest[1..].split_once(quote)?;
        // With anything else behind it, it's only a part of the name.
        rest.trim_start().starts_with([',', ')']).then(|| name.to_string())
    };
    let first = code.split("env_var").skip(1).filter_map(|rest| name(rest.trim_start().strip_prefix('(')?));
    // It can also be env_var(default="…", var="…").
    let named = code.split("var").skip(1).filter_map(|rest| name(rest.trim_start().strip_prefix('=')?));
    first.chain(named).collect()
}

/// One readable line instead of a stack of template frames.
fn explain(error: &Error) -> String {
    let mut deepest = error;
    let mut line = error.line();
    while let Some(inner) = std::error::Error::source(deepest).and_then(|e| e.downcast_ref::<Error>()) {
        deepest = inner;
        line = line.or(inner.line());
    }
    let what = deepest.detail().map(str::to_string).unwrap_or_else(|| deepest.kind().to_string());
    match line {
        Some(line) => format!("Line {line}: {what}"),
        None => what,
    }
}

/// Lists the macros in a file, and turns dbt's {% test %} blocks into macros, which is what they are.
/// As in dbt, whatever stands between macros is left out, and a macro inside another one is an error.
fn macro_tags(text: &str) -> Result<(String, Vec<String>), String> {
    let (mut out, mut names, mut rest) = (String::with_capacity(text.len()), Vec::new(), text);
    let mut inside = false;
    loop {
        let Some(at) = rest.find(['{']) else {
            keep(&mut out, rest, inside);
            return Ok((out, names));
        };
        let (before, from) = rest.split_at(at);
        keep(&mut out, before, inside);
        rest = from;
        if rest.starts_with("{#") {
            let end = rest.find("#}").map_or(rest.len(), |i| i + 2);
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        if rest.starts_with("{{") {
            let (expression, after) = rest.split_at(end_of_tag(rest, "}}"));
            keep(&mut out, expression, inside);
            rest = after;
            continue;
        }
        if !rest.starts_with("{%") {
            if inside {
                out.push('{');
            }
            rest = &rest[1..];
            continue;
        }
        let (tag, behind) = rest.split_at(end_of_tag(rest, "%}"));
        rest = behind;
        let body = tag[2..].trim_start_matches(['-', '+']).trim_start();
        let word = body.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or("");
        let after = body[word.len()..].trim_start();
        let name: String = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let lead = &tag[..tag.len() - tag[2..].trim_start_matches(['-', '+']).len()];
        match word {
            "macro" | "test" | "data_test" if inside => {
                let line = text[..text.len() - rest.len()].matches('\n').count() + 1;
                return Err(format!("Line {line}: the macro before '{name}' has to end first"));
            }
            // What's raw is only text, even if it looks like the end of a macro.
            "raw" => {
                let (raw, after) = rest.split_at(end_of_raw(rest));
                keep(&mut out, tag, inside);
                keep(&mut out, raw, inside);
                rest = after;
            }
            "macro" => {
                inside = true;
                out.push_str(&format!("{lead} macro {PREFIX}{after}"));
                names.push(name);
            }
            "test" | "data_test" => {
                inside = true;
                out.push_str(&format!("{lead} macro {PREFIX}test_{after}"));
                names.push(format!("test_{name}"));
            }
            "endtest" | "enddata_test" => {
                inside = false;
                out.push_str(&format!("{lead} endmacro {after}"));
            }
            // Can't be used, which has to be said. So it stays, and then the file doesn't parse.
            "materialization" => {
                inside = true;
                out.push_str(tag);
            }
            "endmacro" => {
                inside = false;
                out.push_str(tag);
            }
            _ => keep(&mut out, tag, inside),
        }
    }
}

/// Text outside macros is left out, except for its line breaks, so that messages name the right line.
fn keep(out: &mut String, text: &str, inside: bool) {
    if inside {
        out.push_str(text);
    } else {
        out.extend(text.matches('\n'));
    }
}

/// Just behind the end of a tag. What's in quotes doesn't end it.
pub(crate) fn end_of_tag(text: &str, close: &str) -> usize {
    let (mut quote, mut escaped) = (None, false);
    for (at, c) in text.char_indices().skip(2) {
        match quote {
            Some(_) if escaped => escaped = false,
            Some(_) if c == '\\' => escaped = true,
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if text[at..].starts_with(close) => return at + close.len(),
            None => {}
        }
    }
    text.find(close).map_or(text.len(), |at| at + close.len())
}

/// Just behind {% endraw %}.
fn end_of_raw(text: &str) -> usize {
    let mut at = 0;
    while let Some(found) = text[at..].find("{%") {
        at += found + 2;
        let word = text[at..].trim_start_matches(['-', '+']).trim_start();
        if word.strip_prefix("endraw").is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')) {
            return text[at..].find("%}").map_or(text.len(), |end| at + end + 2);
        }
    }
    text.len()
}

pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A name that someone wrote in SQL, without the quotes around it. A quote in the name itself still counts double in there.
pub fn unquoted(name: &str) -> &str {
    name.strip_prefix('"').and_then(|name| name.strip_suffix('"')).unwrap_or(name)
}

pub fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jinja() -> Jinja {
        let profile = Profile { target: "dev".into(), schema: "main".into(), ..Profile::default() };
        let target = Target::new(&profile, "workshop");
        let vars = serde_json::json!({"cutoff": 7}).as_object().unwrap().clone();
        Jinja::new("p", &target, vars)
    }

    #[test]
    fn scan_finds_dependencies_and_config() {
        let mut j = jinja();
        let (seen, error) = j.scan(
            "{{ config(materialized='table', tags=['a']) }}\nselect * from {{ ref('x') }} join {{ source('raw', 'y') }} using (id) where n > {{ var('cutoff') }}",
        );
        assert_eq!(error, None);
        assert_eq!(seen.refs, ["x"]);
        assert_eq!(seen.sources, [("raw".to_string(), "y".to_string())]);
        assert_eq!(seen.config["materialized"], "table");
    }

    #[test]
    fn macros_can_call_macros_from_other_files_and_test_blocks_work() {
        let mut j = jinja();
        let bad = j.add_macros(vec![
            ("a.sql".into(), "{% macro cents(c) %}({{ round_to(c) }} / 100){% endmacro %}".into()),
            ("b.sql".into(), "{# {% macro no() %} #}{%- macro round_to(c) -%} round({{ c }}) {%- endmacro -%}".into()),
            (
                "c.sql".into(),
                "{% test positive(model, column_name) %}select * from {{ model }} where {{ column_name }} <= 0{% endtest %}".into(),
            ),
            ("d.sql".into(), "{% materialization x %}{% endmaterialization %}".into()),
            ("g.sql".into(), r#"{% macro quoted() %}{% set end = "{% endmacro %}\"" %}{{ '{% macro x %}' ~ end }}{% endmacro %}"#.into()),
            ("e.sql".into(), "{% macro outer() %}1\n{% macro inner() %}2{% endmacro %}3{% endmacro %}".into()),
            (
                "f.sql".into(),
                "{% raw %}\n{% macro no() %}{% endraw %}{% macro raw() %}{% raw %}{% endmacro %}{% endraw %}!{% endmacro %}".into(),
            ),
        ]);
        assert_eq!(bad.iter().map(|(file, _)| file.as_str()).collect::<Vec<_>>(), ["d.sql", "e.sql"]);
        let quoted = j.compile("{{ quoted() }}", &Relation::table("w", "main", "t"), Map::new(), false);
        assert_eq!(quoted.unwrap(), "{% macro x %}{% endmacro %}\"");
        assert_eq!(bad[1].1, "Line 2: the macro before 'inner' has to end first");
        let this = Relation::table("w", "main", "t");
        assert_eq!(j.compile("{{ raw() }}", &this, Map::new(), false).unwrap(), "{% endmacro %}!");
        let this = Relation::table("w", "main", "t");
        assert_eq!(j.compile("{{ cents('amount') }}", &this, Map::new(), false).unwrap(), "(round(amount) / 100)");
        assert!(j.has_macro("test_positive") && !j.has_macro("no"));
        assert_eq!(
            j.compile("{{ test_positive(model=this, column_name='n') }}", &this, Map::new(), false).unwrap(),
            "select * from \"w\".\"main\".\"t\" where n <= 0"
        );
    }

    #[test]
    fn return_ends_a_macro_and_keeps_its_value() {
        let mut j = jinja();
        let bad = j.add_macros(vec![(
            "a.sql".into(),
            "{% macro pick(n) %}noise{% if n > 1 %}{{ return('many') }}{% endif %}{% do return('one') %}more noise{% endmacro %}
             {% macro days() %}{{ return(['mon', 'tue']) }}{% endmacro %}
             {% macro outer() %}[{{ pick(5) }}]{% endmacro %}
             {% macro forever() %}{{ forever() }}{% endmacro %}
             {% macro broken() %}{{ return(ref('nope')) }}{% endmacro %}"
                .into(),
        )]);
        assert!(bad.is_empty(), "{bad:?}");
        let this = Relation::table("w", "main", "t");
        let mut show = |text: &str| j.compile(text, &this, Map::new(), false);
        assert_eq!(show("{{ pick(2) }} {{ pick(1) }} {{ outer() }}").unwrap(), "many one [many]");
        assert_eq!(show("{% for d in days() %}{{ d }}{% if not loop.last %}, {% endif %}{% endfor %}").unwrap(), "mon, tue");
        assert!(show("{{ forever() }}").unwrap_err().contains("never seems to finish"));
        assert!(show("{{ broken() }}").unwrap_err().contains("'nope'"));
        assert!(show("{{ return(1) }}").unwrap_err().contains("inside a macro"));
    }

    #[test]
    fn defaults_work_by_position_and_by_name() {
        let mut j = jinja();
        let this = Relation::table("w", "main", "t");
        let mut show = |text: &str| j.compile(text, &this, Map::new(), false);
        assert_eq!(show("{{ var('cutoff', 1) }} {{ var('gone', 2) }} {{ var('gone', default=3) }}").unwrap(), "7 2 3");
        assert_eq!(show("{% if var('gone', none) is none %}nothing{% endif %}").unwrap(), "nothing");
        assert_eq!(show("{{ env_var('GREMLIN_TEST_GONE', 'a') }}{{ env_var('GREMLIN_TEST_GONE', default='b') }}").unwrap(), "ab");
        assert_eq!(show("{{ config.get('gone', default='c') }}").unwrap(), "c");
        assert!(show("{{ var('gone') }}").unwrap_err().contains("no value"));
        assert_eq!(
            render_profile_text("{% if env_var('GREMLIN_TEST_GONE', '') %}a{% else %}b{% endif %}", &Settings::default()).unwrap(),
            "b"
        );
    }

    #[test]
    fn finds_the_settings_that_code_asks_for() {
        let names = |code: &str| asked_by(code, &Settings::default()).into_iter().collect::<Vec<_>>();
        assert_eq!(names("{{ env_var('A') if env_var( \"B\", '') else env_var(var='C') }}"), ["A", "B", "C"]);
        assert_eq!(names("{{ env_var(default='(a, b)', var = \"D\") }}"), ["D"]);
        // Only the whole name counts, and one that isn't set doesn't keep the others out of sight.
        assert_eq!(names("{{ env_var('A') }}.{{ env_var('D_' ~ 'E') }}{{ env_var(var='F_' ~ 'G') }}"), ["A", "D_E", "F_G"]);
        assert!(names("env_var").is_empty() && names("{{ var('F') }}").is_empty() && asked("env_var('D_' ~ 'E')").is_empty());
        assert_eq!(asked("env_var(default=env_var('A', '('), var='B')"), BTreeSet::from(["A".into(), "B".into()]));
        assert!(only_settings("a") && only_settings("{{ env_var('A', 'b') | lower }}"));
        assert!(!only_settings("{{ 'a' if target is defined else 'b' }}") && !only_settings("{{ var('A') }}") && !only_settings("{{ a"));
    }

    #[test]
    fn missing_features_are_named_instead_of_counting_as_false() {
        let mut j = jinja();
        let this = Relation::table("w", "main", "t");
        let error = j.compile("select {% if graph.nodes %}1{% else %}2{% endif %}", &this, Map::new(), false).unwrap_err();
        assert_eq!(error, format!("graph.nodes isn't {NOT_YET}"));
        let error = j.compile("select {{ graph.nodes | length }}", &this, Map::new(), false).unwrap_err();
        assert_eq!(error, format!("graph.nodes isn't {NOT_YET}"));
        let error = j.compile("{{ run_query(sql='select 1') }}", &this, Map::new(), false).unwrap_err();
        assert!(error.contains("isn't supported"), "{error}");
        // One template's problem never sticks to the next.
        j.compile("{% if graph.nodes %}{% endif %}{{ nope() }}", &this, Map::new(), false).unwrap_err();
        assert_eq!(j.compile("select 2", &this, Map::new(), false).unwrap(), "select 2");
    }

    #[test]
    fn errors_name_the_line_and_the_problem() {
        let mut j = jinja();
        let this = Relation::table("w", "main", "t");
        let error = j.compile("select 1\nfrom {{ ref('nope') }}", &this, Map::new(), false).unwrap_err();
        assert_eq!(error, "Line 2: there is no model or seed called 'nope'");
        // A typo must not quietly turn into broken SQL.
        assert!(j.compile("select {{ typo }}", &this, Map::new(), false).is_err());
        assert!(j.compile("{{ env_var('DBT_ENV_SECRET_X') }}", &this, Map::new(), false).unwrap_err().contains("secret"));
        assert!(
            j.compile("{% for a in range(99999) %}{% for b in range(99999) %}x{% endfor %}{% endfor %}", &this, Map::new(), false).is_err()
        );
    }
}
