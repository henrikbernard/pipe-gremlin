//! Which check would have noticed, the way it's written in gremlin.yml or in a dbt project. It's only shown as code when it
//! really does, and when it has nothing to say about the good data.

use super::{raid::Raid, *};
use crate::{
    attack::{
        Advice, Report, State, Trick, file_name, is_template, plain,
        postgres::{Raw, key},
        reference, safe_limit, shown, yaml_text, yml_lines,
    },
    dbt::Manifest,
    jinja::quote_ident,
    pipeline::{FILE, checks_in},
    postgres::{Reader, look, quick_count, reading, refused},
    project::is_call,
};

/// Looking for the best check must never take long.
const LIMIT: Option<Duration> = Some(Duration::from_secs(15));

/// The raw table in two databases: the first one has the good data, and the second one what the gremlin made of it.
struct Bench<'a> {
    root: &'a Path,
    raw: &'a Raw,
    good: Reader<'a>,
    bad: Reader<'a>,
    /// Only for a dbt project.
    dbt: Option<InDbt<'a>>,
}

/// How someone writes a test for a raw table in a dbt project.
pub(super) struct InDbt<'a> {
    pub project: &'a Project,
    pub manifest: &'a Manifest,
    /// Where the raw table is listed. None when that's in a package, because nobody changes anything in there.
    pub file: Option<&'a str>,
    /// What the project calls it: the source, and the table in it.
    pub source: (&'a str, &'a str),
    /// Whether the values for a test go under "arguments".
    pub arguments: bool,
}

/// Why there's nothing to show for a check.
enum No {
    /// It would already fail on the good data.
    Red,
    /// It misses the attack, or it takes too long to know.
    Unsure,
}

impl InDbt<'_> {
    fn listed(&self, column: &str, quoted: bool, check: &str, text: String) -> Result<Advice, No> {
        let test = match check.split_once(": ") {
            Some((name, values)) if self.arguments => format!("{name}: {{arguments: {{values: {values}}}}}"),
            Some((name, values)) => format!("{name}: {{values: {values}}}"),
            None => check.into(),
        };
        let code = yml_lines(Some(self.source), "", column, quoted, &test);
        let (code, file) = code.zip(self.file).ok_or(No::Unsure)?;
        Ok(Advice { text, file: Some(file.into()), code: Some(code), ..Advice::default() })
    }

    fn own(&self, root: &Path, what: &str, text: String, sql: &dyn Fn(&str) -> String) -> Result<Advice, No> {
        let base = file_name(&format!("{}_{what}", self.source.1));
        // dbt wants another name for every test, wherever it is.
        let free = |name: &String| {
            let known = self.manifest.places.contains_key(&format!("test.{}.{name}", self.project.name));
            !known && !root.join(&self.project.tests).join(format!("{name}.sql")).exists()
        };
        let mut names = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}_{n}") });
        let name = names.find(free).filter(|_| !is_template(&sql(""))).ok_or(No::Unsure)?;
        let code = sql(&reference(Some(self.source), "")) + "\n";
        Ok(Advice { text, file: Some(format!("{}/{name}.sql", self.project.tests)), code: Some(code), ..Advice::default() })
    }
}

impl Bench<'_> {
    /// Whether this query finds nothing in the good data and something in the broken data.
    fn notices(&mut self, sql: &str) -> Result<(), No> {
        let found = |(client, own): &mut Reader| quick_count(client, own, &as_query(sql)).ok();
        match found(&mut self.good) {
            Some(0) if found(&mut self.bad).is_some_and(|n| n > 0) => Ok(()),
            Some(1..) => Err(No::Red),
            _ => Err(No::Unsure),
        }
    }

    /// A check on one column. It's read by the same code that reads gremlin.yml, so what's tried here is exactly what
    /// it's going to do. dbt has the same ones.
    fn listed(&mut self, column: &str, check: &str, text: String) -> Result<Advice, No> {
        let code = format!("checks:\n  {}:\n    {}:\n      - {check}\n", in_yml(&self.raw.name), yaml_text(column));
        match checks_in(&code).as_deref() {
            Ok([(table, sql)]) if *table == self.raw.name => self.notices(sql)?,
            _ => return Err(No::Unsure),
        }
        let quoted = self.named(column) != column;
        match &self.dbt {
            Some(dbt) => dbt.listed(column, quoted, check, text),
            None => Ok(Advice { text, file: Some(FILE.into()), code: Some(code), ..Advice::default() }),
        }
    }

    /// A query in a file of its own.
    fn own(&mut self, what: &str, text: String, sql: &dyn Fn(&str) -> String) -> Result<Advice, No> {
        let here = self.table();
        self.notices(&sql(&here))?;
        if let Some(dbt) = &self.dbt {
            return dbt.own(self.root, what, text, sql);
        }
        let Name { schema, name } = &self.raw.name;
        let table = if schema == "public" { name.clone() } else { format!("{schema}_{name}") };
        let base = file_name(&format!("{table}_{what}"));
        // Never one that's already about something else.
        let mut names = (1..).map(|n| if n == 1 { format!("checks/{base}.sql") } else { format!("checks/{base}_{n}.sql") });
        let file = names.find(|name| !self.root.join(name).exists()).ok_or(No::Unsure)?;
        let listing = format!("checks:\n  {file}: {}\n", in_yml(&self.raw.name));
        Ok(Advice { text, file: Some(file), code: Some(sql(&here) + "\n"), listing: Some(listing), check: None })
    }

    /// The raw table, the way it's written in a query.
    fn table(&mut self) -> String {
        let Name { schema, name } = &self.raw.name;
        format!("{}.{}", self.named(schema), self.named(name))
    }

    /// Only with quotes when it needs them. Postgres knows best when that is.
    fn named(&mut self, name: &str) -> String {
        let named = self.good.0.query_one("SELECT quote_ident($1)", &[&name]).ok();
        named.and_then(|row| row.try_get(0).ok()).unwrap_or_else(|| quote_ident(name))
    }
}

/// The name of a table, the way someone writes it in gremlin.yml.
fn in_yml(name: &Name) -> String {
    let short = name.schema == "public" && !name.name.contains('.');
    let text = if short { name.name.clone() } else { format!("{}.{}", name.schema, name.name) };
    if text.split('.').all(plain) { text } else { serde_json::Value::from(text).to_string() }
}

/// The step that stopped with an error, and by then had already changed something that people see.
fn halfway(report: &Report) -> Option<&str> {
    let broken = |id: &String| report.verdict.nodes.get(id).is_some_and(|fate| fate.state == State::Broken);
    let mut failed = report.verdict.alarms.iter().filter(|alarm| alarm.changed.iter().any(broken));
    failed.find_map(|alarm| alarm.step.as_deref())
}

/// The views that people look at and that show the raw table itself, so nothing can come in between.
fn windows<'a>(raid: &'a Raid, seen: &[&'a Node]) -> Vec<&'a Node> {
    let mut shows: HashSet<&str> = HashSet::from([raid.node().id.as_str()]);
    // Parents come first.
    for node in raid.project.nodes.iter().filter(|node| raid.is_live(node)) {
        if node.parents.iter().any(|parent| shows.contains(parent.as_str())) {
            shows.insert(&node.id);
        }
    }
    seen.iter().copied().filter(|node| shows.contains(node.id.as_str())).collect()
}

/// What to say about an attack that got through.
pub(super) fn advice(raid: &Raid, root: &Path, dbt: Option<InDbt>, report: &Report, good: Reader, bad: Reader) -> Advice {
    let (node, raw, trick) = (raid.node(), &raid.raw, report.attack.trick);
    let words = |text: String| Advice { text, ..Advice::default() };
    let check = if dbt.is_some() { "test" } else { "check" };
    let seen = shown(&raid.project, node, &report.verdict.reached);
    if let Some(step) = halfway(report) {
        return words(format!(
            "The step {step} stopped halfway, but what it had changed by then stayed. Let it do everything in one transaction. Then nothing changes when it fails."
        ));
    }
    let gone = |node: &&&Node| node.kind == Kind::View && report.verdict.nodes.get(&node.id).is_some_and(|fate| !fate.readable);
    let gone: Vec<&str> = seen.iter().filter(gone).map(|node| node.name.as_str()).collect();
    if dbt.is_some() && trick == Trick::Gone && !gone.is_empty() {
        return words(format!(
            "{} {} gone. Postgres throws a view away together with a column that it shows, and dbt stopped before it could make it again. As a table, it would still have its rows.",
            gone.join(", "),
            if gone.len() == 1 { "is" } else { "are" }
        ));
    }
    let noticed = |stops: bool| {
        let mut alarms = report.verdict.alarms.iter().filter(|alarm| alarm.node == node.id && alarm.stops == stops);
        alarms.find_map(|alarm| node.checks.iter().find(|check| Some(&check.id) == alarm.check.as_ref()))
    };
    if let Some(own) = noticed(true) {
        let views = windows(raid, &seen);
        if !views.is_empty() {
            let better = if views.iter().all(|view| raid.is_in_dbt(view)) {
                format!("Let dbt make it a table. Then it keeps what it has until that {check} passes.")
            } else {
                "Let it read something that a step makes after that check.".into()
            };
            let views: Vec<&str> = views.iter().map(|view| view.name.as_str()).collect();
            return words(format!(
                "The {check} {} on {} stopped everything after it, but {} shows that table itself, so people saw the broken data right away. {better}",
                own.name,
                node.name,
                views.join(", ")
            ));
        }
        let direct = |id: &&String| raid.project.node(id).is_some_and(|end| end.kind == Kind::Exposure && end.parents.contains(&node.id));
        if let Some(end) = report.verdict.reached.iter().find(direct).and_then(|id| raid.project.node(id)) {
            return words(format!(
                "{} reads {} itself, so no {check} can keep broken data away from it. Let it read a model instead. dbt only builds that again when the {check}s on {} pass.",
                end.name, node.name, node.name
            ));
        }
    }
    if let Some(own) = noticed(false) {
        return words(format!(
            "The {check} {} on {} noticed, but it only warns. Without \"severity: warn\", everything after it waits.",
            own.name, node.name
        ));
    }

    let is_dbt = dbt.is_some();
    let mut bench = Bench { root, raw, good, bad, dbt };
    let column = report.attack.column.clone().unwrap_or_default();
    let (name, table) = (bench.named(&column), bench.table());
    match trick {
        Trick::Twice => match reading(bench.good.0, bench.good.1, LIMIT, |t| key(t, raw)) {
            Ok(Some(key)) => {
                let text = format!("Check that {key} is never repeated.");
                bench.listed(&key, "unique", text.clone()).unwrap_or_else(|_| words(text))
            }
            Ok(None) => words("No single column tells these rows apart, so you need a check on a combination of columns.".into()),
            Err(_) => words("Check that whatever tells these rows apart is never repeated.".into()),
        },
        Trick::Lost => words(
            "A row that isn't there looks like nothing at all. Compare the number of rows with the system they come from, or with the days before."
                .into(),
        ),
        Trick::Nothing => {
            let sql = |table: &str| format!("SELECT 'nothing arrived' AS problem\nWHERE NOT EXISTS (SELECT 1 FROM {table})");
            let text = "Check that something arrived.";
            bench.own("arrived", text.into(), &sql).unwrap_or_else(|_| words(text.into()))
        }
        Trick::Empty => {
            let text = format!("Check that {column} is never empty.");
            bench.listed(&column, "not_null", text.clone()).unwrap_or_else(|no| match no {
                No::Red => words(format!(
                    "{column} is already empty in some rows, so a plain not_null would always fail. A {} of your own can say how many are normal.",
                    if is_dbt { "test" } else { "query" }
                )),
                No::Unsure => words(text),
            })
        }
        // Whoever reads it first.
        Trick::Gone if raid.project.nodes.iter().find(|other| other.parents.contains(&node.id)).is_some_and(|other| raid.is_in_dbt(other)) => words(format!(
            "Name {column} in the first model that reads this table, instead of using select *. Then the build stops when it's gone."
        )),
        Trick::Gone => words(format!(
            "Name {column} in the first step that reads this table, instead of using SELECT *. Then that step stops when it's gone."
        )),
        Trick::Strange => {
            let known = format!("(SELECT DISTINCT {name}::text FROM {table} WHERE {name} IS NOT NULL ORDER BY 1) AS known");
            let text = format!("Say which values {column} may have.");
            let known = match look(bench.good.0, bench.good.1, &known, 12) {
                Ok(known) if !known.more => known.rows.into_iter().filter_map(|mut row| row.pop().flatten()),
                Ok(_) => {
                    return words(format!(
                        "{column} has too many different values to list. If they come from another table, a relationships check finds the strange ones."
                    ));
                }
                Err(_) => return words(text),
            };
            let known: Vec<String> = known.collect();
            // dbt runs a value like var('x'), and puts the others between quotes without looking inside.
            if is_dbt && known.iter().any(|value| is_call(value) || value.contains('\'')) {
                return words(format!("{text} Some of them mean something else to dbt, so write a test of your own that lists them."));
            }
            let values: Vec<String> = known.iter().map(|value| yaml_text(value)).collect();
            bench.listed(&column, &format!("accepted_values: [{}]", values.join(", ")), text.clone()).unwrap_or_else(|_| words(text))
        }
        Trick::Wild => {
            let highest = reading(bench.good.0, bench.good.1, LIMIT, |t| {
                Ok(t.query_one(&format!("SELECT max({name})::float8 FROM {table}"), &[]).map_err(refused)?.get::<_, Option<f64>>(0))
            });
            let limit = highest.ok().flatten().and_then(|highest| Some((highest, safe_limit(highest)?)));
            let found = limit.and_then(|(highest, limit)| {
                let text = format!("Check that {column} stays below a limit. It's {highest} at most today.");
                let sql = |table: &str| format!("SELECT *\nFROM {table}\nWHERE {name} > {limit}");
                bench.own(&format!("{column}_too_big"), text, &sql).ok()
            });
            found.unwrap_or_else(|| words(format!("Pick a limit for {column} that makes sense, and write a {check} that looks for rows above it.")))
        }
        Trick::Ahead => {
            let sql = |table: &str| format!("SELECT *\nFROM {table}\nWHERE {name} > current_date + 1");
            let text = format!("Check that {column} is never in the future.");
            bench.own(&format!("{column}_in_the_future"), text, &sql).unwrap_or_else(|_| {
                words(format!("Pick the last date that makes sense for {column}, and write a {check} that looks for later ones."))
            })
        }
    }
}
