//! Builds small real projects and looks at what ends up in the database.

mod common;

use std::{
    fs,
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use common::{cells, project, run, state, write};
use duckdb::Connection;
use gremlin::{
    engine::Engine,
    floor::{CheckStatus, Factory, RunRequest, Status},
};
use tempfile::TempDir;

#[test]
fn bad_data_stops_before_it_spreads() {
    let dir = project(&[
        ("seeds/orders.csv", "id,amount\n1,10\n2,\n3,30\n"),
        ("models/clean.sql", "select * from {{ ref('orders') }}"),
        ("models/report.sql", "select sum(amount) as total from {{ ref('clean') }}"),
        ("models/other.sql", "select count(*) as n from {{ ref('orders') }}"),
        (
            "models/schema.yml",
            "models:\n  - name: clean\n    columns:\n      - {name: amount, data_tests: [not_null]}\n      - {name: id, tests: [unique]}\n",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());

    let clean = state(&engine, "model.clean");
    assert_eq!((clean.status, clean.rows), (Status::Built, Some(3)));
    let check = &clean.checks["test.not_null_clean_amount"];
    assert_eq!((check.status, check.failures), (CheckStatus::Failed, Some(1)));
    assert_eq!(clean.checks["test.unique_clean_id"].status, CheckStatus::Passed);
    assert_eq!(state(&engine, "model.report").status, Status::Skipped);
    assert_eq!(state(&engine, "model.other").status, Status::Built);
    let evidence = engine.failing_rows("model.clean", "test.not_null_clean_amount", 10).unwrap();
    assert_eq!(evidence.rows, [[Some("2".to_string()), None]]);

    // Fix the data on disk, and everything goes through.
    write(dir.path(), "seeds/orders.csv", "id,amount\n1,10\n2,20\n3,30\n");
    assert!(engine.reload().unwrap());
    assert_eq!(state(&engine, "seed.orders").status, Status::Changed);
    run(&engine, RunRequest::default());
    assert_eq!(cells(&engine, "model.report"), [[Some("60".to_string())]]);

    // Someone tries something else and takes it back. Then the file has another date, but there's nothing to build.
    for (rows, status) in [("1,10\n", Status::Changed), ("1,10\n2,20\n3,30\n", Status::Built)] {
        write(dir.path(), "seeds/orders.csv", &format!("id,amount\n{rows}"));
        engine.reload().unwrap();
        assert_eq!(state(&engine, "seed.orders").status, status);
    }
}

#[test]
fn what_someone_takes_back_is_still_what_it_was() {
    let dir = project(&[
        ("models/a.sql", "select unnest([1, 1]) as x"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
        ("models/broken.sql", "select nope from {{ ref('a') }}"),
        ("models/s.yml", "models: [{name: b, columns: [{name: x, data_tests: [unique]}]}]\n"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let states = || serde_json::to_value(engine.states()).unwrap();
    let before = states();
    assert_eq!(before["model.b"]["checks"]["test.unique_b_x"]["status"], "failed");
    assert_eq!(before["model.broken"]["status"], "error");

    // Without the check, with something else in a model, without the mistake, and without a model.
    let edits = [("s.yml", Some("models: []\n")), ("b.sql", Some("select 2 as x")), ("broken.sql", Some("select 1 as x")), ("a.sql", None)];
    for (name, text) in edits {
        let path = dir.path().join("models").join(name);
        let written = fs::read(&path).unwrap();
        text.map_or_else(|| fs::remove_file(&path), |text| fs::write(&path, text)).unwrap();
        engine.reload().unwrap();
        assert_ne!(states(), before, "{name}");
        fs::write(&path, written).unwrap();
        engine.reload().unwrap();
        assert_eq!(states(), before, "{name}");
    }
}

#[test]
fn warnings_do_not_stop_anything() {
    let dir = project(&[
        ("models/a.sql", "select null as x"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
        (
            "models/s.yml",
            "models:\n  - name: a\n    columns:\n      - name: x\n        data_tests:\n          - not_null: {config: {severity: warn}}\n",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(state(&engine, "model.a").checks["test.not_null_a_x"].status, CheckStatus::Failed);
    assert_eq!(state(&engine, "model.b").status, Status::Built);
}

#[test]
fn a_failed_build_keeps_the_old_table() {
    let dir = project(&[("models/t.sql", "{{ config(materialized='table') }} select 1 as x")]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    write(dir.path(), "models/t.sql", "{{ config(materialized='table') }} select nope as x");
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    let failed = state(&engine, "model.t");
    assert_eq!(failed.status, Status::Error);
    assert!(failed.message.unwrap().contains("nope"));
    assert_eq!(cells(&engine, "model.t"), [[Some("1".to_string())]]);

    // Editing something else doesn't make the failure go away.
    write(dir.path(), "models/u.sql", "select 1 as y");
    engine.reload().unwrap();
    assert_eq!(state(&engine, "model.t").status, Status::Error);
}

#[test]
fn a_model_can_change_between_view_and_table() {
    let dir = project(&[("models/t.sql", "select 1 as x")]);
    let engine = Engine::open(dir.path()).unwrap();
    for (kind, x) in [("table", 2), ("view", 3), ("incremental", 4), ("view", 5)] {
        run(&engine, RunRequest::default());
        write(dir.path(), "models/t.sql", &format!("{{{{ config(materialized='{kind}') }}}} select {x} as x"));
        engine.reload().unwrap();
        run(&engine, RunRequest::default());
        assert_eq!(state(&engine, "model.t").message, None);
        assert_eq!(cells(&engine, "model.t"), [[Some(x.to_string())]]);
    }
}

#[test]
fn incremental_models_replace_matching_rows_and_add_new_ones() {
    let dir = project(&[
        ("seeds/raw.csv", "id,v\n1,a\n2,b\n"),
        (
            "models/history.sql",
            "{{ config(materialized='incremental', unique_key='id') }}
             select * from {{ ref('raw') }} {% if is_incremental() %} where id >= (select max(id) from {{ this }}) {% endif %}",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    write(dir.path(), "seeds/raw.csv", "id,v\n1,changed\n2,changed\n3,c\n");
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    let row = |id: &str, v: &str| vec![Some(id.to_string()), Some(v.to_string())];
    // Row 1 is older than what the model looks at, so it stays as it was.
    assert_eq!(cells(&engine, "model.history"), [row("1", "a"), row("2", "changed"), row("3", "c")]);
    run(&engine, RunRequest { full_refresh: true, ..RunRequest::default() });
    assert_eq!(cells(&engine, "model.history")[0], row("1", "changed"));
}

#[test]
fn your_own_database_is_only_read_and_is_let_go_afterwards() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: users}, {name: missing}]\n"),
        ("models/u.sql", "select * from {{ source('app', 'users') }}"),
        ("models/m.sql", "select * from {{ source('app', 'missing') }}"),
        ("models/naughty.sql", "select * from (delete from shop.main.users returning *)"),
    ]);
    let path = dir.path().join("shop.duckdb");
    Connection::open(&path).unwrap().execute_batch("create table users as select 7 as id").unwrap();
    let before = fs::read(&path).unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(cells(&engine, "model.u"), [[Some("7".to_string())]]);
    assert_eq!(state(&engine, "source.app.missing").status, Status::Error);
    assert_eq!(state(&engine, "model.m").status, Status::Skipped);
    assert_eq!(state(&engine, "model.naughty").status, Status::Error);
    assert_eq!(fs::read(&path).unwrap(), before);
    // While Gremlin is open but idle, dbt can still write to the same file.
    Connection::open(&path).unwrap().execute_batch("insert into users values (8)").unwrap();
    assert_eq!(cells(&engine, "model.u").len(), 2);
}

#[test]
fn choosing_one_machine_builds_only_what_it_needs() {
    let dir = project(&[
        ("models/a.sql", "select 1 as x"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
        ("models/c.sql", "select * from {{ ref('b') }}"),
        ("models/z.sql", "select 1 as x"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    let only = |node: &str, downstream| RunRequest { node: Some(node.into()), downstream, ..RunRequest::default() };
    run(&engine, only("model.b", false));
    let built = |engine: &Engine| {
        let mut ids: Vec<_> = engine.states().into_iter().filter(|s| s.1.status == Status::Built).map(|s| s.0).collect();
        ids.sort();
        ids.join(" ")
    };
    assert_eq!(built(&engine), "model.a model.b");
    run(&engine, only("model.a", true));
    assert_eq!(built(&engine), "model.a model.b model.c");
    assert!(engine.plan(&only("model.nope", false)).is_err());
}

#[test]
fn stop_ends_a_long_query_and_a_new_run_can_start() {
    let slow = "select count(*) as n from range(4000000) a, range(4000000) b where hash(a.range, b.range) = 1";
    let dir =
        project(&[("models/slow.sql", &format!("{{{{ config(materialized='table') }}}} {slow}")), ("models/quick.sql", "select 1 as x")]);
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    let plan = engine.plan(&RunRequest::default()).unwrap();
    assert!(engine.plan(&RunRequest::default()).is_err(), "two runs at once");
    let worker = {
        let engine = engine.clone();
        thread::spawn(move || engine.execute(plan).unwrap())
    };
    while engine.states()["model.slow"].status != Status::Running {
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    engine.stop();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(worker.join().unwrap().stopped);
    assert_eq!(state(&engine, "model.slow").status, Status::New);
    run(&engine, RunRequest { node: Some("model.quick".into()), ..RunRequest::default() });
    assert_eq!(state(&engine, "model.quick").status, Status::Built);
}

#[test]
fn results_survive_a_restart() {
    let dir = project(&[("models/a.sql", "select 1 as x"), ("models/b.sql", "select 2 as x")]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    // A second Gremlin on the same project would fight over the same database.
    let second = std::process::Command::new(env!("CARGO_BIN_EXE_gremlin")).arg("run").arg(dir.path()).output().unwrap();
    assert_eq!(second.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&second.stderr).contains("already has this project open"));
    drop(engine);
    write(dir.path(), "models/b.sql", "select 3 as x");
    let engine = Engine::open(dir.path()).unwrap();
    assert_eq!(state(&engine, "model.a").status, Status::Built);
    assert_eq!(state(&engine, "model.b").status, Status::Changed);
}

#[test]
fn settings_follow_the_same_order_as_dbt() {
    let dir = project(&[
        (
            "dbt_project.yml",
            "name: shop\nprofile: shop\nvars: {shop: {limit: 2}}\nmodels:\n  +materialized: table\n  shop:\n    staging: {+materialized: view, +schema: stage}\n",
        ),
        ("models/top.sql", "select {{ var('limit') }} as x"),
        ("models/staging/one.sql", "select 1 as x"),
        ("models/staging/two.sql", "{{ config(materialized='ephemeral') }} select 2 as x -- a comment at the end"),
        ("models/staging/three.sql", "select * from {{ ref('two') }}"),
        ("models/staging/off.sql", "{{ config(enabled=false) }} select 1"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    let project = engine.project();
    let kinds: Vec<_> = project.nodes.iter().map(|n| format!("{}:{:?}", n.name, n.kind)).collect();
    assert_eq!(kinds.len(), 4);
    for expected in ["top:Table", "one:View", "two:Ephemeral", "three:View"] {
        assert!(kinds.iter().any(|k| k == expected), "{expected} not in {kinds:?}");
    }
    assert_eq!(project.node("model.one").unwrap().relation.as_ref().unwrap().schema, "main_stage");
    run(&engine, RunRequest::default());
    assert_eq!(cells(&engine, "model.three"), [[Some("2".to_string())]]);
}

#[test]
fn problems_in_the_project_are_explained() {
    let open = |files: &[(&str, &str)]| {
        let dir = project(files);
        Engine::open(dir.path()).map(|e| e.project()).map_err(|e| format!("{e:#}"))
    };
    let circle = open(&[("models/a.sql", "select * from {{ ref('b') }}"), ("models/b.sql", "select * from {{ ref('a') }}")]);
    assert!(circle.unwrap_err().contains("circle: "));
    let twice = open(&[("models/a.sql", "select 1"), ("models/x/a.sql", "select 1")]);
    assert!(twice.unwrap_err().contains("unique"));
    // One broken file doesn't keep the rest of the project closed.
    let project =
        open(&[("models/a.sql", "select * from {{ ref('gone') }}"), ("models/b.sql", "{% if %}"), ("models/c.sql", "select 1")]).unwrap();
    assert!(project.node("model.a").unwrap().error.as_ref().unwrap().contains("'gone'"));
    assert!(project.node("model.b").unwrap().error.is_some());
    assert!(project.node("model.c").unwrap().error.is_none());
    let checks = open(&[
        ("models/a.sql", "select 1 as x"),
        ("models/s.yml", "models: [{name: a, data_tests: [dbt_utils.fewer_rows_than: {compare_model: ref('a')}]}]"),
    ]);
    assert!(checks.unwrap().node("model.a").unwrap().checks[0].sql.as_ref().unwrap_err().contains("dbt_utils"));
}

#[test]
fn hostile_names_and_paths_stay_text() {
    let dir = project(&[("seeds/it's \"odd\".csv", "a \"b\",c'd\n1,x\n"), ("models/m.sql", "select * from {{ ref('it\\'s \"odd\"') }}")]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(state(&engine, "model.m").message, None);
    assert_eq!(engine.rows("model.m", 5).unwrap().rows.len(), 1);
    assert_eq!(engine.columns("model.m").unwrap().len(), 2);
}

#[test]
fn seeds_get_the_same_types_as_in_dbt() {
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: shop\nseeds: {shop: {typed: {+column_types: {CODE: varchar}}}}\n"),
        (
            "seeds/kinds.csv",
            "small,odd,under,padded,dec,round,mixed,day,moment,flag,yesno,blank,spaced,txt\n\
             1,1.5,1_000,007,1.50,1e3,1,2026-01-02,2026-01-02 03:04:05,true,yes,, a ,hello\n\
             -2,nan,5,010,2,2.0,x,2026-02-03,2026-01-02,False,no,,b,NULL\n\
             ,,,,,,,,,,,,,\n",
        ),
        ("seeds/typed.csv", "code,n\n007,1\n"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(state(&engine, "seed.kinds").message, None);
    let rows = engine.rows("seed.kinds", 10).unwrap();
    let types: Vec<_> = rows.columns.iter().map(|c| format!("{} {}", c.name, c.kind)).collect();
    assert_eq!(
        types,
        [
            "small INTEGER",
            "odd DOUBLE",
            "under INTEGER",
            "padded INTEGER",
            "dec DOUBLE",
            "round INTEGER",
            "mixed VARCHAR",
            "day DATE",
            "moment TIMESTAMP",
            "flag BOOLEAN",
            "yesno VARCHAR",
            "blank INTEGER",
            "spaced VARCHAR",
            "txt VARCHAR"
        ]
    );
    let text = |row: usize, column: usize| rows.rows[row][column].as_deref();
    assert_eq!((text(0, 1), text(0, 2), text(0, 3), text(0, 5)), (Some("1.5"), Some("1000"), Some("7"), Some("1000")));
    assert_eq!((text(0, 10), text(0, 12), text(1, 13)), (Some("yes"), Some(" a "), None));
    assert!(rows.rows[2].iter().all(|cell| cell.is_none()));
    assert_eq!(cells(&engine, "seed.typed"), [[Some("007".to_string()), Some("1".to_string())]]);
}

#[test]
fn a_check_that_breaks_stops_what_follows() {
    let dir = project(&[
        ("models/a.sql", "select 1 as x"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
        ("models/c.sql", "select 1 as x"),
        ("models/d.sql", "select * from {{ ref('c') }}"),
        (
            "models/s.yml",
            "models:\n  - name: a\n    columns: [{name: gone, data_tests: [{not_null: {config: {severity: warn}}}]}]\n\
             \x20 - {name: c, data_tests: [dbt_utils.at_least_one: {field: x}]}\n",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(state(&engine, "model.a").checks["test.not_null_a_gone"].status, CheckStatus::Error);
    assert_eq!(state(&engine, "model.b").status, Status::Skipped);
    // Building just the next machine doesn't get around it.
    run(&engine, RunRequest { node: Some("model.b".into()), ..RunRequest::default() });
    assert_eq!(state(&engine, "model.b").status, Status::Skipped);
    // Not supported yet, which says nothing about the data. But the command mustn't call it a success.
    assert_eq!(state(&engine, "model.d").status, Status::Built);
    drop(engine);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_gremlin")).args(["run", "--select", "c"]).arg(dir.path()).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 couldn't run"));
}

#[cfg(unix)]
#[test]
fn a_project_cannot_make_gremlin_write_elsewhere() {
    let (dir, other) = (project(&[("models/a.sql", "select 1 as x")]), tempfile::tempdir().unwrap());
    let victim = other.path().join("victim");
    fs::write(&victim, "mine").unwrap();
    fs::create_dir(dir.path().join(".gremlin")).unwrap();
    // DuckDB writes to the .wal file by itself.
    for name in [".gitignore", "workshop.duckdb.wal"] {
        let planted = dir.path().join(".gremlin").join(name);
        let kinds: [fn(&Path, &Path) -> std::io::Result<()>; 2] = [|a, b| std::os::unix::fs::symlink(a, b), |a, b| fs::hard_link(a, b)];
        for link in kinds {
            link(&victim, &planted).unwrap();
            assert!(Engine::open(dir.path()).is_err_and(|e| e.to_string().contains("is a link")));
            assert_eq!(fs::read_to_string(&victim).unwrap(), "mine");
            fs::remove_file(&planted).unwrap();
        }
    }
    Engine::open(dir.path()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn odd_file_names_do_not_end_the_program() {
    let dir = project(&[("macros/names.sql", "{% macro generate_schema_name(custom, node) %}main{% endmacro %}")]);
    fs::create_dir(dir.path().join("models")).unwrap();
    let name = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"odd\xff.sql");
    fs::write(dir.path().join("models").join(name), "select 1 as x").unwrap();
    assert_eq!(Engine::open(dir.path()).unwrap().project().nodes.len(), 1);
}

fn history(config: &str) -> TempDir {
    let model = format!("{{{{ config(materialized='incremental', {config}) }}}} select * from {{{{ ref('raw') }}}}");
    project(&[("seeds/raw.csv", "id,v\n1,a\n2,b\n"), ("models/history.sql", &model)])
}

#[test]
fn append_never_deletes() {
    let dir = history("incremental_strategy='append', unique_key='id'");
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    run(&engine, RunRequest::default());
    assert_eq!(cells(&engine, "model.history").len(), 4);
}

#[test]
fn a_key_that_went_missing_does_not_wipe_the_history() {
    let dir = history("unique_key='id'");
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    write(dir.path(), "models/history.sql", "{{ config(materialized='incremental', unique_key='id') }} select v from {{ ref('raw') }}");
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    let state = state(&engine, "model.history");
    assert_eq!(state.status, Status::Error);
    assert!(state.message.unwrap().contains("unique_key"));
    assert_eq!(cells(&engine, "model.history").len(), 2);
}

#[test]
fn a_model_can_refuse_to_be_rebuilt_from_scratch() {
    let dir = history("full_refresh=false, incremental_strategy='append'");
    let engine = Engine::open(dir.path()).unwrap();
    assert!(!engine.project().node("model.history").unwrap().lasts);
    run(&engine, RunRequest::default());
    run(&engine, RunRequest { full_refresh: true, ..RunRequest::default() });
    assert_eq!(cells(&engine, "model.history").len(), 4);
}

#[test]
fn new_columns_wait_for_a_rebuild_from_scratch() {
    let dir = history("unique_key='id'");
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    write(
        dir.path(),
        "models/history.sql",
        "{{ config(materialized='incremental', unique_key='id') }} select 'new' as extra, v, id from {{ ref('raw') }}",
    );
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(state(&engine, "model.history").message, None);
    assert_eq!(engine.columns("model.history").unwrap().len(), 2);
    assert!(engine.project().node("model.history").unwrap().lasts);
    run(&engine, RunRequest { full_refresh: true, ..RunRequest::default() });
    assert_eq!(engine.columns("model.history").unwrap().len(), 3);
}

#[test]
fn settings_that_would_change_the_result_are_refused() {
    for config in
        ["merge_exclude_columns=['v']", "incremental_predicates=['id > 1']", "incremental_strategy='microbatch'", "on_schema_change='fail'"]
    {
        let dir = history(config);
        let project = Engine::open(dir.path()).unwrap().project();
        let error = project.node("model.history").unwrap().error.clone();
        assert!(error.is_some_and(|e| e.contains("isn't supported yet")), "{config}");
    }
}

#[test]
fn a_red_light_also_stops_a_single_build() {
    let dir = project(&[
        ("models/a.sql", "select null as x"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
        ("models/s.yml", "models: [{name: a, columns: [{name: x, data_tests: [not_null]}]}]"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    run(&engine, RunRequest { node: Some("model.b".into()), ..RunRequest::default() });
    assert_eq!(state(&engine, "model.b").status, Status::Skipped);
}

#[test]
fn a_view_that_cannot_be_read_does_not_replace_a_working_one() {
    let dir = project(&[("models/v.sql", "select 1 as x")]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    write(dir.path(), "models/v.sql", "select cast('no' || range as int) as x from range(2) where cast('no' || range as int) = 1");
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(state(&engine, "model.v").status, Status::Error);
    assert_eq!(cells(&engine, "model.v"), [[Some("1".to_string())]]);
}

#[test]
fn checks_work_on_ephemeral_models_filtered_rows_and_through_macros() {
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: shop\ndata_tests: {+severity: warn}\n"),
        ("models/e.sql", "{{ config(materialized='ephemeral') }} select 1 as id union all select null -- a comment"),
        ("models/people.sql", "select 1 as id"),
        ("models/t.sql", "select 1 as id union all select 2 union all select 9"),
        (
            "tests/generic/known.sql",
            "{% test known(model, column_name) %} select * from {{ model }} where {{ column_name }} not in (select id from {{ ref('people') }}) {% endtest %}",
        ),
        (
            "models/s.yml",
            "models:\n  - name: e\n    columns: [{name: id, data_tests: [not_null]}]\n  - name: t\n    columns:\n      - name: id\n        \
             data_tests:\n          - relationships: {arguments: {to: ref('people'), field: id}, config: {where: 'id < 5'}}\n          - known\n",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    let project = engine.project();
    let check = |node: &str, name: &str| project.node(node).unwrap().checks.iter().find(|c| c.name == name).unwrap().clone();
    assert!(check("model.t", "known").needs.contains(&"model.people".to_string()));
    assert!(!check("model.t", "known").blocking);
    run(&engine, RunRequest::default());
    let failures = |node: &str, id: &str| state(&engine, node).checks[id].failures;
    assert_eq!(failures("model.e", "test.not_null_e_id"), Some(1));
    assert_eq!(failures("model.t", "test.relationships_t_id"), Some(1));
    assert_eq!(failures("model.t", "test.known_t_id"), Some(2));
}

#[test]
fn settings_in_yml_files_can_use_jinja() {
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: shop\nmodels: {shop: {off: {+enabled: \"{{ target.name == 'prod' }}\"}}}\n"),
        ("macros/names.sql", "{% macro generate_schema_name(custom, node) %}{{ node.resource_type }}_{{ node.fqn[1] }}{% endmacro %}"),
        ("models/off/a.sql", "select 1 as x"),
        ("models/sales/b.sql", "select 1 as x"),
        ("models/s.yml", "models: [{name: b, config: {alias: \"{{ target.name }}_b\"}}]"),
    ]);
    let project = Engine::open(dir.path()).unwrap().project();
    assert!(project.node("model.a").is_none());
    assert_eq!(project.node("model.b").unwrap().relation.as_ref().unwrap().sql, "\"workshop\".\"model_sales\".\"dev_b\"");
}

#[test]
fn gremlin_never_writes_in_your_database() {
    let own = "shop: {target: dev, outputs: {dev: {type: duckdb, path: .gremlin/workshop.duckdb}}}\n";
    for (profile, expected) in [
        (own, "Gremlin's own folder"),
        ("shop: {target: dev, outputs: {dev: {type: duckdb, path: models/../.gremlin/trial-1.duckdb}}}\n", "Gremlin's own folder"),
        ("shop: {target: dev, outputs: {dev: {type: duckdb, path: no/such/../../.gremlin/new.duckdb}}}\n", "Gremlin's own folder"),
        ("shop: {target: dev, outputs: {dev: {type: duckdb, path: data/workshop.duckdb}}}\n", "Give yours another name"),
    ] {
        let dir = project(&[("models/a.sql", "select 1 as x")]);
        drop(Engine::open(dir.path()).unwrap());
        write(dir.path(), "profiles.yml", profile);
        assert!(format!("{:#}", Engine::open(dir.path()).err().unwrap()).contains(expected));
    }
    let dir = project(&[
        ("profiles.yml", "shop: {target: dev, outputs: {dev: {type: duckdb, path: ':memory:', attach: [{path: archive.duckdb}]}}}\n"),
        ("models/s.yml", "sources: [{name: app, tables: [{name: users}]}]"),
    ]);
    let project = Engine::open(dir.path()).unwrap().project();
    assert!(project.node("source.app.users").unwrap().error.as_ref().unwrap().contains("in memory"));
}

#[test]
fn endless_ephemeral_models_are_stopped_in_time() {
    let mut files = vec![("models/e0.sql".to_string(), "{{ config(materialized='ephemeral') }} select 1 as x".to_string())];
    for i in 1..40 {
        let text = format!(
            "{{{{ config(materialized='ephemeral') }}}} select * from {{{{ ref('e{0}') }}}} union all select * from {{{{ ref('e{0}') }}}}",
            i - 1
        );
        files.push((format!("models/e{i}.sql"), text));
    }
    let files: Vec<_> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let project = Engine::open(project(&files).path()).unwrap().project();
    assert!(project.nodes.iter().any(|n| n.error.as_ref().is_some_and(|e| e.contains("too long"))));
}

#[test]
fn keys_work_as_in_dbt() {
    let dir = project(&[
        ("seeds/raw.csv", "id,order,v\n1,1,a\n1,2,b\n"),
        ("models/several.sql", "{{ config(materialized='incremental', unique_key=['id', 'order']) }} select * from {{ ref('raw') }}"),
        ("models/both.sql", "{{ config(materialized='incremental', unique_key=\"id || '-' || v\") }} select id, v from {{ ref('raw') }}"),
        ("models/word.sql", "{{ config(materialized='incremental', unique_key='order') }} select * from {{ ref('raw') }}"),
        (
            "models/merged.sql",
            "{{ config(materialized='incremental', incremental_strategy='merge', unique_key='id') }}
             select id, v from {{ ref('raw') }} {% if is_incremental() %} where v in ('new', 'c') {% endif %}",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    write(dir.path(), "seeds/raw.csv", "id,order,v\n1,2,new\n2,3,c\n");
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    let values = |model: &str| -> Vec<String> {
        let mut values: Vec<_> = cells(&engine, model).into_iter().map(|mut row| row.pop().unwrap().unwrap()).collect();
        values.sort();
        values
    };
    assert_eq!(values("model.several"), ["a", "c", "new"]);
    assert_eq!(values("model.both"), ["a", "b", "c", "new"]);
    // Both rows with the key are updated, where delete+insert would leave one.
    assert_eq!(values("model.merged"), ["c", "new", "new"]);
    // dbt doesn't quote a single key either, so this fails there too. Nothing is lost.
    assert!(state(&engine, "model.word").message.unwrap().contains("syntax error"));
    assert_eq!(values("model.word"), ["a", "b"]);
}

#[test]
fn what_a_later_run_reads_has_to_be_announced() {
    let sql = "{{ config(materialized='incremental') }} select 1 as x
        {% if is_incremental() %} union all select x from {{ ref('other') }} {% endif %}";
    let dir = project(&[
        ("models/other.sql", "select 2 as x"),
        ("models/hidden.sql", sql),
        ("models/told.sql", &format!("-- depends_on: {{{{ ref('other') }}}}\n{sql}")),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    assert_eq!(engine.project().node("model.told").unwrap().parents, ["model.other"]);
    run(&engine, RunRequest::default());
    assert_eq!(state(&engine, "model.hidden").status, Status::Built);
    run(&engine, RunRequest::default());
    assert!(state(&engine, "model.hidden").message.unwrap().contains("-- depends_on: {{ ref('other') }}"));
    assert_eq!(cells(&engine, "model.told").len(), 3);
}

#[test]
fn a_check_that_refuses_its_settings_stops_what_follows() {
    let dir = project(&[
        ("models/a.sql", "select 1 as x"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
        ("models/s.yml", "models: [{name: a, data_tests: [picky]}]"),
        ("tests/generic/picky.sql", "{% test picky(model) %}{{ exceptions.raise_compiler_error('no thanks') }}{% endtest %}"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let check = &state(&engine, "model.a").checks["test.picky_a"];
    assert_eq!((check.status, check.stops), (CheckStatus::Error, true));
    assert_eq!(state(&engine, "model.b").status, Status::Skipped);
}

#[test]
fn bad_data_far_upstream_is_noticed_too() {
    let dir = project(&[
        ("models/a.sql", "select 1 as x"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
        ("models/c.sql", "select * from {{ ref('b') }}"),
        ("tests/fine.sql", "select * from {{ ref('a') }} where x = 2"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    write(dir.path(), "models/a.sql", "select 2 as x");
    engine.reload().unwrap();
    let only = |id: &str| RunRequest { node: Some(id.into()), ..RunRequest::default() };
    run(&engine, only("model.a"));
    assert!(state(&engine, "model.a").checks["test.fine"].stops);
    run(&engine, only("model.c"));
    assert_eq!(state(&engine, "model.c").status, Status::Skipped);
}

#[test]
fn checks_follow_the_settings_of_their_folder() {
    let dir = project(&[
        ("models/staging/a.sql", "select 1 as x union all select 1"),
        ("models/staging/s.yml", "models: [{name: a, columns: [{name: x, data_tests: [unique]}]}]"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
    ]);
    write(dir.path(), "dbt_project.yml", "name: shop\nprofile: shop\ndata_tests: {shop: {staging: {+severity: warn}}}\n");
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let check = &state(&engine, "model.a").checks["test.unique_a_x"];
    assert_eq!((check.status, check.stops), (CheckStatus::Failed, false));
    assert_eq!(state(&engine, "model.b").status, Status::Built);
}

#[test]
fn a_setting_that_cannot_be_read_is_an_error() {
    let dir = history("incremental_strategy='append'");
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    // This was meant to protect the table, so guessing "no" would cost someone their history.
    write(dir.path(), "models/s.yml", "models: [{name: history, config: {full_refresh: \"{{ var('allowed') }}\"}}]");
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    run(&engine, RunRequest { full_refresh: true, ..RunRequest::default() });
    assert!(state(&engine, "model.history").message.unwrap().contains("The setting 'full_refresh' can't be read"));
    assert_eq!(cells(&engine, "model.history").len(), 2);
}

#[test]
fn a_check_that_could_not_run_yet_is_not_a_success() {
    let dir = project(&[
        ("models/a.sql", "select 1 as x"),
        ("models/lookup.sql", "select 1 as x"),
        ("models/s.yml", "models: [{name: a, columns: [{name: x, data_tests: [{relationships: {to: ref('lookup'), field: x}}]}]}]"),
    ]);
    let gremlin = |args: &[&str]| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_gremlin")).arg("run").args(args).arg(dir.path()).output().unwrap();
        (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let (code, text) = gremlin(&["--select", "a"]);
    assert!(code == Some(1) && text.contains("was not checked") && text.contains("1 not checked"), "{text}");
    assert_eq!(gremlin(&[]).0, Some(0));
}

#[test]
fn a_semicolon_at_the_end_is_refused_as_in_dbt() {
    let dir = project(&[("models/a.sql", "select 1 as x;")]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert!(state(&engine, "model.a").message.unwrap().contains("syntax error at or near \";\""));
}

/// dbt sees a number in each of these and then can't load it. So a seed that works here works there.
#[test]
fn seeds_that_dbt_refuses_are_refused() {
    let refused = [("big", "3000000000"), ("huge", "1e400"), ("percent", "5%"), ("money", "$5"), ("comma", "\"1,000\""), ("nan", "nan")];
    let files: Vec<_> = refused.iter().map(|(name, value)| (format!("seeds/{name}.csv"), format!("a\n1\n{value}\n"))).collect();
    let mut files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    files.push(("seeds/exact.csv", "a\n1\n9007199254740993.5e0\n"));
    files.push(("seeds/told.csv", "a\n1\n5%\n"));
    files.push(("seeds/s.yml", "seeds: [{name: told, config: {column_types: {a: varchar}}}]"));
    let dir = project(&files);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    for (name, _) in refused {
        let state = state(&engine, &format!("seed.{name}"));
        assert_eq!(state.status, Status::Error, "{name}");
        assert!(state.message.unwrap().contains("set column_types"), "{name}");
    }
    assert_eq!(engine.rows("seed.exact", 5).unwrap().columns[0].kind, "DOUBLE");
    assert_eq!(cells(&engine, "seed.told")[1], [Some("5%".to_string())]);
}

#[test]
fn settings_mean_what_they_mean_in_dbt() {
    let dir = project(&[
        (
            "dbt_project.yml",
            "name: shop\nprofile: shop\nmodels:\n  shop:\n    off: {+enabled: no}\n    odd: {+alias: \"{{ '007' }}\"}\n    later: {+enabled: \"{{ target.name == 'prod' }}\"}\n",
        ),
        ("models/off.sql", "select 1 as x"),
        ("models/later.sql", "select 1 as x"),
        ("models/odd.sql", "select 'yes' as answer"),
        (
            "models/s.yml",
            "sources: [{name: gone, config: {enabled: \"{{ target.name == 'prod' }}\"}, tables: [{name: t}]}]
models:
  - name: odd
    columns:
      - name: answer
        data_tests:
          - accepted_values: {values: [yes, no]}
          - accepted_values: {name: quoted, values: ['yes', 'no'], severity: \"{{ 'warn' }}\"}
          - not_null: {enabled: \"{{ target.name == 'prod' }}\"}
",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    let project = engine.project();
    assert_eq!(project.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["model.odd"]);
    assert_eq!(project.nodes[0].relation.as_ref().unwrap().name, "007");
    run(&engine, RunRequest::default());
    // Without quotes these are true and false, which the text 'yes' isn't. A trap, and the same one as in dbt.
    let failures: Vec<_> = state(&engine, "model.odd").checks.values().map(|c| c.failures).collect();
    assert_eq!(failures, [Some(1), Some(0)]);
}

#[test]
fn a_target_is_what_profiles_yml_says() {
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: mine\n"),
        ("profiles.yml", "mine: {target: dev, outputs: {dev: {type: duckdb, path: shop.duckdb, threads: 8}}}\n"),
        ("models/a.sql", "select '{{ target.threads + 1 }} {{ target.profile_name }} {{ target['target_name'] }} {{ target.path }}' as x"),
        ("models/b.sql", "{% if target.settings %} select 1 as x {% else %} select 2 as x {% endif %}"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(cells(&engine, "model.a"), [[Some("9 mine dev shop.duckdb".to_string())]]);
    assert!(state(&engine, "model.b").message.unwrap().contains("target.settings isn't supported"));
}

#[test]
fn what_dbt_warns_about_is_said_here_as_well() {
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: shop\nseeds: {shop: {codes: {column_types: {code: varchar}}}}\n"),
        ("seeds/codes.csv", "code\n0012\n"),
        ("models/s.yml", "models: [{name: typo, columns: [{name: x, data_tests: [not_null]}]}]\nseeds: [{name: codes}]\n"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    let notices = engine.project().notices.join("\n");
    assert!(notices.contains("models/s.yml describes 'typo', but there is no model or seed with that name."), "{notices}");
    assert!(notices.contains("+column_types") && !notices.contains("'codes'"), "{notices}");
    run(&engine, RunRequest::default());
    assert_eq!(cells(&engine, "seed.codes"), [[Some("12".to_string())]]);
}

/// dbt stops at each of these. Going on would mean guessing, and full_refresh protects data.
#[test]
fn settings_of_the_wrong_kind_are_errors() {
    let wrong = [
        ("enabled: 'false'", "enabled"),
        ("full_refresh: 'false'", "full_refresh"),
        ("full_refresh: 0", "full_refresh"),
        ("materialized: yes", "materialized"),
        ("materialized: incremental, unique_key: [id, no]", "unique_key"),
        ("materialized: incremental, unique_key: [id, null]", "unique_key"),
        ("materialized: incremental, unique_key: 5", "unique_key"),
        ("materialized: incremental, incremental_strategy: yes", "incremental_strategy"),
    ];
    for (config, named) in wrong {
        let yml = format!("models: [{{name: a, config: {{{config}}}}}]");
        let dir = project(&[("models/a.sql", "select 1 as id"), ("models/s.yml", &yml)]);
        let project = Engine::open(dir.path()).unwrap().project();
        assert!(project.nodes[0].error.as_ref().is_some_and(|e| e.contains(named)), "{config}: {:?}", project.nodes[0].error);
    }
    let fine = "models: [{name: a, config: {enabled: null, full_refresh: !!bool 'false', materialized: incremental, unique_key: []}}]";
    let dir = project(&[("models/a.sql", "select 1 as id"), ("models/s.yml", fine)]);
    let engine = Engine::open(dir.path()).unwrap();
    assert_eq!(engine.project().nodes[0].error, None);
    run(&engine, RunRequest::default());
    run(&engine, RunRequest { full_refresh: true, ..Default::default() });
    assert_eq!(cells(&engine, "model.a").len(), 2, "full_refresh: false keeps what's there");

    let checked = "models: [{name: a, columns: [{name: id, data_tests: [{unique: {severity: loud}}, {not_null: {enabled: 'false'}}]}]}]";
    let dir = project(&[("models/a.sql", "select 1 as id"), ("models/s.yml", checked)]);
    let project = Engine::open(dir.path()).unwrap().project();
    assert!(project.nodes[0].checks.iter().all(|c| c.sql.is_err()) && project.nodes[0].checks.len() == 2);
}

/// Only what Gremlin can't do yet lets the rest go on. A check of the project that refuses doesn't.
#[test]
fn a_check_that_talks_like_gremlin_still_stops_the_line() {
    let refuses = "{% test refuses(model) %}{{ exceptions.raise_compiler_error('This is not supported yet') }}{% endtest %}";
    let dir = project(&[
        ("macros/t.sql", refuses),
        ("models/a.sql", "select 1 as id"),
        ("models/b.sql", "select * from {{ ref('a') }}"),
        ("models/s.yml", "models: [{name: a, data_tests: [refuses]}]"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_ne!(state(&engine, "model.b").status, Status::Built);
}

#[test]
fn the_workshop_stays_out_of_git() {
    let dir = project(&[("models/a.sql", "select 1 as id"), (".gremlin/.gitignore", "")]);
    Engine::open(dir.path()).unwrap();
    assert_eq!(fs::read_to_string(dir.path().join(".gremlin/.gitignore")).unwrap(), "*\n");
}

/// A check in marts.yml doesn't belong to the folder marts, but dbt_project.yml can name one check.
#[test]
fn checks_get_settings_by_folder_and_by_name() {
    let dir = project(&[
        (
            "dbt_project.yml",
            "name: shop\nprofile: shop\ndata_tests:\n  shop:\n    marts: {+severity: warn}\n    folder: {+severity: warn}\n    \
             mine: {+severity: warn}\n    unique_c_id: {+severity: warn}\n    accepted_values_c_id__5_5__True: {+severity: warn}\n    \
             source_not_null_raw_t_x: {+severity: warn}\n",
        ),
        ("models/a.sql", "select null as id"),
        ("models/marts.yml", "models: [{name: a, columns: [{name: id, data_tests: [not_null]}]}]"),
        ("models/folder/b.sql", "select null as id"),
        ("models/folder/x.yml", "models: [{name: b, columns: [{name: id, data_tests: [not_null]}]}]"),
        ("models/c.sql", "select 1 as id"),
        (
            "models/y.yml",
            "sources: [{name: raw, tables: [{name: t, columns: [{name: x, data_tests: [not_null, unique]}]}]}]
models: [{name: c, columns: [{name: id, data_tests: [unique, {accepted_values: {values: ['5.5', yes]}}, {not_null: {name: mine}}, not_null]}]}]",
        ),
    ]);
    let project = Engine::open(dir.path()).unwrap().project();
    let blocking =
        |id: &str| -> Vec<bool> { project.nodes.iter().find(|n| n.id == id).unwrap().checks.iter().map(|c| c.blocking).collect() };
    assert_eq!(blocking("model.a"), [true]);
    assert_eq!(blocking("model.b"), [false]);
    assert_eq!(blocking("model.c"), [false, false, false, true]);
    assert_eq!(blocking("source.raw.t"), [false, true]);
}

#[test]
fn a_check_has_to_show_what_it_reads_too() {
    let late = "{% if execute %} union all select * from {{ ref('b') }} where id = 5{% endif %}";
    let by_hand = format!("select * from {{{{ ref('a') }}}} where id = 5{late}");
    let generic = format!("{{% test late(model) %}}select * from {{{{ model }}}} where id = 5{late}{{% endtest %}}");
    let hinted = format!("-- depends_on: {{{{ ref('b') }}}}\n{by_hand}");
    let dir = project(&[
        ("models/a.sql", "select 1 as id"),
        ("models/b.sql", "select 1 as id"),
        ("models/s.yml", "models: [{name: a, data_tests: [late]}]"),
        ("macros/t.sql", &generic),
        ("tests/by_hand.sql", &by_hand),
        ("tests/hinted.sql", &hinted),
        ("tests/only_late.sql", "{% if execute %}select * from {{ ref('b') }}{% endif %}"),
    ]);
    let project = Engine::open(dir.path()).unwrap().project();
    let checks: Vec<_> = project.nodes.iter().flat_map(|n| &n.checks).collect();
    let refused: Vec<_> =
        checks.iter().filter(|c| c.sql.as_ref().is_err_and(|e| e.contains("depends_on"))).map(|c| c.name.as_str()).collect();
    assert_eq!((checks.len(), refused), (4, vec!["late", "by_hand", "only_late"]));
}

#[test]
fn only_macros_count_in_a_macro_file() {
    let dir = project(&[
        (
            "macros/m.sql",
            "{% set y = twice(1) %}\n{# {% macro old() %} #}\n{% macro twice(n) %}{{ n * 2 }}{% endmacro %}\nnotes {{ nope() }}\n",
        ),
        ("models/a.sql", "select {{ twice(2) }} as x"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(cells(&engine, "model.a"), [[Some("4".to_string())]]);
}

#[cfg(unix)]
#[test]
fn an_open_editor_does_not_break_the_project() {
    let dir = project(&[("models/a.sql", "select 1 as x")]);
    std::os::unix::fs::symlink("someone@somewhere.1234", dir.path().join("models/.#a.sql")).unwrap();
    assert_eq!(Engine::open(dir.path()).unwrap().project().nodes.len(), 1);
}

#[test]
fn yml_merges_equal_test_names_and_unknown_databases() {
    let dir = project(&[
        ("profiles.yml", "base: &base {type: duckdb, path: shop.duckdb}\nshop: {target: dev, outputs: {dev: {<<: *base, schema: mine}}}\n"),
        ("models/a.sql", "select 1 as x"),
        ("models/s.yml", "sources: [{name: app, database: workshop, tables: [{name: users}]}]"),
        ("tests/one/same.sql", "select * from {{ ref('a') }} where x = 1"),
        ("tests/two/same.sql", "select * from {{ ref('a') }} where x = 2"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    let project = engine.project();
    assert_eq!(project.node("model.a").unwrap().relation.as_ref().unwrap().schema, "mine");
    assert!(project.node("source.app.users").unwrap().error.as_ref().unwrap().contains("no database called 'workshop'"));
    run(&engine, RunRequest::default());
    let mut failures: Vec<_> = state(&engine, "model.a").checks.values().map(|c| c.failures).collect();
    failures.sort();
    assert_eq!(failures, [Some(0), Some(1)]);
}

/// dbt runs these too, wherever they are in the arguments, and with or without curly braces.
#[test]
fn arguments_of_a_check_can_be_code() {
    let checks = "models:
  - name: a
    columns:
      - name: kind
        data_tests:
          - accepted_values: {name: in_list, arguments: {values: [\"var('kind')\", b]}}
          - accepted_values: {name: in_braces, arguments: {values: \"{{ var('kinds') }}\"}}
          - accepted_values: {name: with_dicts, arguments: {values: \"{{ var('gone', {'x': {'y': ['a', 'b']}})['x']['y'] }}\"}}
          - accepted_values: {name: as_text, arguments: {values: [\"var(kind\", a, b]}}
          - accepted_values: {name: wrong, arguments: {values: [\"var('kind')\"]}}
          - accepted_values: {name: mixed, arguments: {values: [\"{{ var('kind') }}!\", b]}}\n";
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: shop\nvars: {kind: a, kinds: [a, b]}\n"),
        ("models/a.sql", "select 'a' as kind union all select 'b'"),
        ("models/s.yml", checks),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let (project, results) = (engine.project(), state(&engine, "model.a").checks);
    let status = |name: &str| results[&project.node("model.a").unwrap().checks.iter().find(|c| c.name == name).unwrap().id].status;
    assert_eq!(["in_list", "in_braces", "with_dicts", "as_text"].map(status), [CheckStatus::Passed; 4]);
    assert_eq!((status("wrong"), status("mixed")), (CheckStatus::Failed, CheckStatus::Error));
}
