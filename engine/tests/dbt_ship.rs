//! Releases of a dbt project on Postgres, with the real dbt. dbt.rs says what these tests need.
#![cfg(unix)]

mod lab;

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

use gremlin::{
    postgres::Address,
    production::What,
    release::{Pad, Stage, Wish},
};
use lab::{
    Lab, Shelf, dbt,
    dock::{Dock, Logins, cargo, lines, to_prod},
    gremlin, says,
};
use tempfile::TempDir;

/// What someone else brings in, and an old table that only one query knows about.
const RAW: &str = "CREATE SCHEMA raw;
    CREATE TABLE raw.shops (id int PRIMARY KEY, name text);
    INSERT INTO raw.shops SELECT i, 'shop ' || i FROM generate_series(0, 4) i;
    CREATE TABLE raw.orders (id int, shop int REFERENCES raw.shops (id), amount numeric);
    INSERT INTO raw.orders SELECT i, i % 5, i FROM generate_series(1, 100) i;
    CREATE SCHEMA legacy;
    CREATE TABLE legacy.prices AS SELECT 1 AS shop, 2 AS factor;";

const FILES: [(&str, &str); 12] = [
    (
        "dbt_project.yml",
        "name: till
version: '1.0'
profile: till
models: {till: {marts: {+materialized: table, +schema: marts}}}
seeds: {till: {+schema: lists}}
on-run-end: ['create table if not exists {{ target.schema }}.runs (target text)', \"insert into {{ target.schema }}.runs values ('{{ target.name }}')\"]
",
    ),
    // The way that many projects do it: in production, nothing comes before the name of a schema.
    (
        "macros/generate_schema_name.sql",
        "{% macro generate_schema_name(own, node) %}
           {{ (own or target.schema) if target.name == 'prod' else target.schema ~ ('_' ~ own if own else '') }}
         {% endmacro %}",
    ),
    ("packages.yml", "packages: [{local: shared}]"),
    ("shared/dbt_project.yml", "name: shared\nversion: '1.0'\n"),
    ("shared/macros/twice.sql", "{% macro twice(column) %}({{ column }} * 2){% endmacro %}"),
    ("models/sources.yml", "sources: [{name: raw, tables: [{name: orders, columns: [{name: id, data_tests: [unique]}]}, {name: shops}]}]"),
    ("models/orders.sql", "select id, shop, {{ shared.twice('amount') }} as amount from {{ source('raw', 'orders') }}"),
    (
        "models/marts/sales.sql",
        "select s.name, sum(o.amount * coalesce(p.factor, 1)) as total from {{ ref('orders') }} o
         join {{ source('raw', 'shops') }} s on s.id = o.shop left join legacy.prices p on p.shop = s.id group by 1",
    ),
    (
        "models/marts/visits.sql",
        "{{ config(materialized='incremental') }} select id, shop from {{ ref('orders') }}
         {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}",
    ),
    ("models/marts/busy.sql", "{{ config(materialized='view') }} select shop, count(*) as visits from {{ ref('visits') }} group by 1"),
    ("seeds/areas.csv", "area,shop\nnorth,1\nsouth,2\n"),
    (
        "snapshots/names.sql",
        "{% snapshot names %} {{ config(target_schema='history', strategy='check', unique_key='id', check_cols=['name']) }}
         select * from {{ source('raw', 'shops') }} {% endsnapshot %}",
    ),
];

/// A dbt project, with its raw data in production.
fn till() -> Option<Dock> {
    dbt()?;
    let mut shelf = Shelf::new()?;
    let mut real = shelf.database("prod");
    real.batch_execute(RAW).unwrap();
    let lab = Lab { dir: TempDir::new().unwrap(), server: shelf.server.clone(), extra: Vec::new() };
    let address = Address::parse(&shelf.server).unwrap();
    let output = format!(
        "{{type: postgres, host: '{}', port: {}, user: '{}', password: \"{{{{ env_var('TILL_PASSWORD') }}}}\", dbname: {}, threads: 4, schema: ",
        address.host(),
        address.port(),
        address.setting("user").unwrap_or("postgres"),
        shelf.made[0],
    );
    let schema = "\"{{ env_var('TILL_SCHEMA', 'main') }}\"";
    lab.write("profiles.yml", &format!("till: {{target: dev, outputs: {{dev: {output}dbt_me}}, prod: {output}{schema}}}}}}}\n"));
    lab.write(".env", &format!("GREMLIN_DB={}\nTILL_PASSWORD={}\n", lab.server, address.password().unwrap_or_default()));
    FILES.iter().for_each(|(path, text)| lab.write(path, text));
    // What "dbt deps" does with a package that's in the project itself.
    fs::create_dir(lab.dir.path().join("dbt_packages")).unwrap();
    symlink("../shared", lab.dir.path().join("dbt_packages/shared")).unwrap();
    let pad = Pad::alone(lab.dir.path()).unwrap();
    Some(Dock { lab, pad, real, shelf })
}

fn refusal(dock: &Dock) -> String {
    format!("{:#}", dock.pad.refresh(dock.pad.start().unwrap(), "prod").expect_err("it should have been refused"))
}

#[test]
fn a_dbt_project_goes_to_production_and_back() {
    let Some(mut dock) = till() else { return };
    let empty = dock.all();
    let (state, entry) = dock.deploy();
    let all = [
        "history.names: New ? > 5",
        "lists.areas: New ? > 2",
        "main.orders: New ? > 100",
        "main.runs: New ? > 1",
        "marts.busy: New ? > 5",
        "marts.sales: New ? > 5",
        "marts.visits: New ? > 100",
    ];
    assert_eq!((lines(&state), entry.number), (all.map(String::from).to_vec(), 1), "{state:#?}");
    // One of the shops has other prices.
    assert_eq!(
        dock.ask("SELECT string_agg(name || ' ' || total, ', ' ORDER BY name) FROM marts.sales WHERE name < 'shop 2'"),
        "shop 0 2100, shop 1 3880"
    );
    assert_eq!(dock.ask("SELECT string_agg(target, ' ') FROM main.runs"), "prod");

    // Someone else looks at a table that dbt throws away every time, and at what's on top of it.
    let others = "CREATE SCHEMA reports; CREATE VIEW reports.best AS SELECT name FROM marts.sales WHERE total > 3000;
        CREATE VIEW reports.busiest AS SELECT shop FROM marts.busy WHERE visits > 20;
        GRANT SELECT ON marts.sales, reports.best TO pg_monitor;
        INSERT INTO raw.orders SELECT i, 2, 100 FROM generate_series(101, 110) i;
        UPDATE raw.shops SET name = 'Corner' WHERE id = 2;";
    dock.real.batch_execute(others).unwrap();
    let before = dock.all();
    // The next version isn't finished yet, and what someone installed is gone.
    dock.lab.write("models/marts/sales.sql", "select {{ nothing that works");
    fs::remove_dir_all(dock.lab.dir.path().join("dbt_packages")).unwrap();
    let (state, entry) = dock.refresh();
    let changed = [
        "history.names: Changed 5 > 6 -1 +2",
        "main.runs: Changed 1 > 2 -0 +1",
        "marts.sales: Changed 5 > 5 -1 +1",
        "marts.visits: Changed 100 > 110 -0 +10",
    ];
    assert_eq!(lines(&state), changed, "{state:#?}");
    assert_eq!(entry.map(|entry| (entry.number, entry.version, entry.what)), Some((2, 1, What::Refresh)));
    assert_eq!(dock.ask("SELECT string_agg(name, ' ' ORDER BY name) FROM reports.best"), "Corner shop 1");
    assert_eq!(dock.ask("SELECT string_agg(shop::text, ' ') FROM reports.busiest"), "2");
    assert_eq!(dock.ask("SELECT has_table_privilege('pg_monitor', 'marts.sales', 'SELECT')"), "true");

    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
    dock.real
        .batch_execute(
            "DROP SCHEMA reports CASCADE; TRUNCATE raw.orders; INSERT INTO raw.orders SELECT i, i % 5, i FROM generate_series(1, 100) i;
        UPDATE raw.shops SET name = 'shop 2' WHERE id = 2",
        )
        .unwrap();
    dock.undo().unwrap();
    assert_eq!(dock.all(), empty);
    assert!(dock.undo().unwrap_err().contains("no release"));
}

#[test]
fn what_is_wrong_stays_out_of_production() {
    let Some(mut dock) = till() else { return };
    let before = dock.all();
    dock.lab.change("models/sources.yml", "{name: shops}", "{name: shops}, {name: returns}");
    dock.lab.write("models/marts/returned.sql", "select * from {{ source('raw', 'returns') }}");
    dock.lab.write("models/marts/given.sql", "{{ config(grants={'select': ['test_nobody_here']}) }} select 1 as id");
    let tests = "models:
  - name: visits
    columns:
      - name: shop
        data_tests:
          - accepted_values: {values: [0, 1, 2, 3]}
          - unique: {config: {warn_if: '>1', error_if: '>1000'}}
";
    dock.lab.write("models/tests.yml", tests);
    let state = dock.rehearse(&to_prod());
    let place = format!("{} (prod)", dock.shelf.made[0]);
    assert_eq!(state.stage, Stage::Blocked, "{state:#?}");
    let all = state.problems.join("\n");
    assert!(all.contains(&format!("There's no raw.returns in {place}.")), "{all}");
    assert!(all.contains("returned can't be built.") && all.contains("role \"test_nobody_here\" does not exist"), "{all}");
    assert!(all.contains("(models/marts/given.sql)") && !all.contains("compiled code"), "{all}");
    assert!(all.contains("visits: accepted_values on shop found 1 bad rows.") && !all.contains("unique"), "{all}");
    let notes = state.notes.join("\n");
    assert!(notes.contains("visits: unique on shop found 5 bad rows."), "{notes}");
    // Nobody has that role, so making it here wouldn't help.
    assert!(!notes.contains("CREATE ROLE"), "{notes}");
    assert_eq!(dock.all(), before);
}

/// Someone else keeps bringing in new orders, and that doesn't stop anything. Only what dbt makes has to be the way it was.
#[test]
fn production_goes_on_meanwhile() {
    let Some(mut dock) = till() else { return };
    let test =
        "models: [{name: visits, columns: [{name: shop, data_tests: [{unique: {config: {severity: warn, store_failures: true}}}]}]}]";
    dock.lab.write("models/tests.yml", test);
    let more = |dock: &mut Dock, id: u32| dock.real.batch_execute(&format!("INSERT INTO raw.orders VALUES ({id}, 1, 1)")).unwrap();
    let state = dock.rehearse(&to_prod());
    more(&mut dock, 101);
    dock.launch();
    assert_eq!(cargo(&state)["dbt_test__audit.unique_visits_shop"], "New ? > 5", "{state:#?}");
    assert_eq!(dock.ask("SELECT concat(count(*), ' ', sum(n_records)) FROM dbt_test__audit.unique_visits_shop"), "5 100");

    let state = dock.rehearse(&to_prod());
    let changed = ["main.runs: Changed 1 > 2 -0 +1", "marts.sales: Changed 5 > 5 -1 +1", "marts.visits: Changed 100 > 101 -0 +1"];
    let found = "dbt_test__audit.unique_visits_shop: Changed 5 > 5 -1 +1";
    assert_eq!(lines(&state), [&[found], changed.as_slice()].concat(), "{state:#?}");
    more(&mut dock, 102);
    dock.real.batch_execute("UPDATE marts.visits SET shop = 9 WHERE id = 1").unwrap();
    let before = dock.all();
    let why = format!("{:#}", dock.pad.launch(dock.pad.start().unwrap(), &state.id, "prod").unwrap_err());
    assert!(why.contains("marts.visits") && !why.contains("raw.orders"), "{why}");
    assert_eq!((dock.pad.state().stage, dock.all()), (Stage::Blocked, before));
}

/// It can also go to where someone works themselves. The gremlin attacks it there just the same.
#[test]
fn the_gremlin_attacks_a_dbt_release_too() {
    let Some(mut dock) = till() else { return };
    for gone in ["models/marts", "snapshots", "seeds"] {
        fs::remove_dir_all(dock.lab.dir.path().join(gone)).unwrap();
    }
    let targets: Vec<_> = dock.pad.targets().unwrap().into_iter().map(|target| (target.name, target.usual, target.problem)).collect();
    assert_eq!(targets, [("dev".into(), true, None), ("prod".into(), false, None)]);
    let state = dock.rehearse(&Wish { target: "dev".into(), ..Wish::default() });
    assert_eq!(lines(&state), ["dbt_me.orders: New ? > 100", "dbt_me.runs: New ? > 1"], "{state:#?}");
    // There's only one test, and it's about something else.
    let holes = state.holes.len();
    assert!(holes > 0 && state.attacks > holes as u64, "{state:#?}");
    let entry = dock.pad.launch(dock.pad.start().unwrap(), &state.id, "dev").unwrap();
    assert_eq!((entry.attacks, entry.got_through.len()), (state.attacks, holes));
    assert_eq!(dock.ask("SELECT concat(count(*), ' ', (SELECT count(*) FROM dbt_me.runs)) FROM dbt_me.orders"), "100 1");
    let left =
        "SELECT count(*) FROM pg_database WHERE datname LIKE 'gremlin_till_%' AND shobj_description(oid, 'pg_database') LIKE '%' || $1";
    assert_eq!(dock.lab.admin().query_one(left, &[&entry.id]).unwrap().get::<_, i64>(0), 0);
}

/// Nobody looks at a refresh before it goes out.
#[test]
fn a_refresh_only_does_what_someone_confirmed() {
    let Some(mut dock) = till() else { return };
    assert!(refusal(&dock).contains("Nothing was released to prod from here yet"));
    // All of these can come from somewhere else than from the files.
    dock.lab.change("models/sources.yml", "{name: orders,", "{name: orders, identifier: \"{{ env_var('TILL_ORDERS', 'orders') }}\",");
    dock.lab.change("models/sources.yml", "{name: shops}", "{name: shops, identifier: \"{{ env_var('TILL_SHOPS', 'shops') }}\"}");
    // Two tests can have the same name.
    let tests = "models:
  - {name: orders, columns: [{name: id, data_tests: [{unique: {name: one_each, config: {enabled: \"{{ env_var('TILL_ONE', 'true') == 'true' }}\"}}}]}]}
  - {name: visits, columns: [{name: id, data_tests: [{unique: {name: one_each}}]}]}
";
    dock.lab.write("models/tests.yml", tests);
    let settings = "data_tests: {+enabled: \"{{ env_var('TILL_TESTS', 'true') == 'true' }}\"}
packages-install-path: \"{{ env_var('TILL_PACKAGES', './dbt_packages') }}\"
models:";
    dock.lab.change("dbt_project.yml", "models:", settings);
    dock.lab.write("models/marts/keys.sql", "select '{{ env_var(\"TILL_PASSWORD\") }}' as password");
    // One of them finds out in the database what there is to read.
    let returns =
        "{% set there = \"select relname from pg_class where relnamespace = 'raw'::regnamespace and relname like 'returns%' order by 1\" %}
        {% for row in run_query(there) if execute %} {{ 'union all' if not loop.first }} select id from raw.{{ row[0] }} {% endfor %}";
    dock.lab.write("models/marts/returns.sql", returns);
    dock.real.batch_execute("CREATE TABLE raw.returns AS SELECT 1 AS id, 1 AS shop, 1 AS amount").unwrap();
    let (state, _) = dock.deploy();
    // Only Gremlin itself knows how to get in there.
    assert_eq!(dock.ask("SELECT password FROM marts.keys"), "none");
    assert!(state.notes[0].starts_with("The project asks for TILL_PASSWORD, and dbt doesn't get to see that, because"), "{state:#?}");
    let env = dock.lab.text(".env");
    dock.lab.write(".env", &(env.clone() + "TILL_SCHEMA=other\n"));
    // This is what a scheduler starts.
    let (code, why) = says(&dock.lab, &["refresh", "--target", "prod"]);
    let said = "This would now make other.orders instead of main.orders, because profiles.yml, an environment variable or dbt itself";
    assert!(code == 2 && why.contains(said), "{code}: {why}");
    for (more, problem) in [
        (
            "TILL_ORDERS=returns\nTILL_TESTS=false",
            "This would now read raw.returns instead of raw.orders and no longer run the test one_each, source_unique_raw_orders_id, because",
        ),
        ("TILL_ORDERS=shops\nTILL_SHOPS=orders", "This would now read raw.orders, raw.shops for something else, because"),
        ("TILL_ONE=false", "This would now no longer run the test one_each, because"),
        ("TILL_PACKAGES=/opt/deps", "outside the project (/opt/deps)"),
        ("TILL_PACKAGES=deps", "This would now take files from deps instead of dbt_packages, because"),
    ] {
        dock.lab.write(".env", &format!("{env}{more}\n"));
        let why = refusal(&dock);
        assert!(why.contains(problem), "{why}");
    }
    dock.lab.write(".env", &env);
    let profile = dock.lab.text("profiles.yml");
    dock.lab.write("profiles.yml", &profile.replace("threads: 4,", "threads: 4, search_path: legacy,"));
    let why = refusal(&dock);
    assert!(why.contains("look for tables in legacy instead of the usual schemas"), "{why}");
    // From now on this one is a password, for another project.
    let other = "bills:\n  outputs: {live: {type: postgres, password: \"{{ env_var('TILL_' ~ 'ONE') }}\"}}\n";
    dock.lab.write("profiles.yml", &format!("{profile}\n{other}"));
    let why = refusal(&dock);
    assert!(why.contains("This would now no longer run the test one_each and also do without TILL_ONE, because"), "{why}");
    dock.lab.write("profiles.yml", &profile);

    // As if someone installed another dbt since.
    let entry = dock.pad.history("prod").unwrap().remove(0).entry;
    let file = format!(".gremlin/releases/{}/release.json", entry.id);
    let kept: serde_json::Value = serde_json::from_str(&dock.lab.text(&file)).unwrap();
    let version = kept["ways"]["dbt"].as_str().unwrap();
    dock.lab.change(&file, &format!("\"dbt\": \"{version}\""), "\"dbt\": \"1.7.0\"");
    let (state, entry) = dock.refresh();
    assert_eq!((lines(&state), entry.unwrap().number), (vec!["main.runs: Changed 1 > 2 -0 +1".into()], 2));
    assert_eq!(
        state.notes,
        [format!("This is dbt {version} now. Release 1 was made with 1.7.0, so something can come out in another way.")]
    );

    // Someone saves another setting while dbt is reading the project, so that comes too late for this one. Also when it has to start over,
    // because there's another table to read.
    dock.real.batch_execute("CREATE TABLE raw.returns_online AS SELECT 2 AS id").unwrap();
    let slow = dock.lab.dir.path().join("slow-dbt");
    let script = format!(
        "#!/bin/sh\n'{}' \"$@\"\ncode=$?\necho TILL_ORDERS=returns >> '{}/.env'\nexit $code\n",
        dbt().unwrap(),
        dock.lab.dir.path().display()
    );
    dock.lab.write("slow-dbt", &script);
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o700)).unwrap();
    let output = gremlin(&dock.lab, &["refresh", "--target", "prod"]).env("GREMLIN_DBT", &slow).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(dock.lab.text(".env").contains("returns"));
    assert_eq!((dock.pad.history("prod").unwrap().len(), dock.ask("SELECT count(*) FROM main.orders")), (3, "100".into()));
    assert_eq!(dock.ask("SELECT string_agg(id::text, ' ' ORDER BY id) FROM marts.returns"), "1 2");

    // The same version, but someone looked at what it does with other settings and wants that.
    dock.lab.write(".env", &(env.clone() + "TILL_SCHEMA=other\n"));
    let state = dock.rehearse(&Wish { from: Some(1), ..to_prod() });
    assert_eq!(cargo(&state)["other.orders"], "New ? > 100", "{state:#?}");
    dock.launch();
    let (_, entry) = dock.refresh();
    assert_eq!(entry.map(|entry| (entry.number, entry.version)), Some((5, 1)));
    dock.lab.write(".env", &env);
    assert!(refusal(&dock).contains("This would now make main.orders instead of other.orders"));
    let last = format!(".gremlin/releases/{}/release.json", dock.pad.history("prod").unwrap()[0].entry.id);
    let mut kept: serde_json::Value = serde_json::from_str(&dock.lab.text(&last)).unwrap();
    kept["ways"].take();
    dock.lab.write(&last, &kept.to_string());
    assert!(refusal(&dock).contains("doesn't know any more how release 5 went about its work"));

    dock.lab
        .write(&format!(".gremlin/releases/{}/project/models/marts/sales.sql", dock.pad.history("prod").unwrap()[4].entry.id), "select 1");
    assert!(refusal(&dock).contains("Something changed the files"));
}

#[test]
fn models_come_and_go() {
    let Some(mut dock) = till() else { return };
    dock.lab.write("models/marts/top.sql", "{{ config(materialized='view') }} select name from {{ ref('sales') }} where total > 3000");
    dock.deploy();
    // This one only exists once dbt is working, and no file says so.
    dock.real.batch_execute("CREATE TABLE legacy.closed AS SELECT 3 AS shop; DELETE FROM raw.orders WHERE id > 90").unwrap();
    let closed = "{% set old = 'lega' ~ 'cy.clo' ~ 'sed' %} select * from {{ old }}";
    dock.lab.write("models/marts/closed.sql", closed);
    // This one gets no new rows, but it does say what it is now.
    dock.lab.write("models/about.yml", "models: [{name: visits, description: Every visit, config: {persist_docs: {relation: true}}}]");
    for gone in ["models/marts/busy.sql", "models/marts/top.sql", "seeds/areas.csv"] {
        fs::remove_file(dock.lab.dir.path().join(gone)).unwrap();
    }
    let (state, _) = dock.deploy();
    // dbt throws away what's on top of a table that it makes again. It leaves everything else where it is.
    let changed =
        ["main.runs: Changed 1 > 2 -0 +1", "marts.closed: New ? > 1", "marts.sales: Changed 5 > 5 -5 +5", "marts.top: Gone 1 > ?"];
    assert_eq!(lines(&state), changed, "{state:#?}");
    assert_eq!(state.others, ["lists.areas", "marts.busy"]);
    assert_eq!(dock.ask("SELECT concat(count(*), ' ', obj_description('marts.visits'::regclass)) FROM marts.visits"), "100 Every visit");
    let second = dock.all();

    let state = dock.rehearse(&Wish { full_refresh: true, ..to_prod() });
    assert_eq!(cargo(&state)["marts.visits"], "Changed 100 > 90 -10 +0", "{state:#?}");
    let state = dock.rehearse(&Wish { from: Some(1), ..to_prod() });
    assert_eq!(
        (state.from, lines(&state)),
        (Some(1), vec!["main.runs: Changed 2 > 3 -0 +1".into(), "marts.top: New ? > 1".into()]),
        "{state:#?}"
    );
    assert_eq!(state.others, ["marts.closed"]);
    assert_eq!(dock.all(), second);
}

/// Every table belongs to a role that several people can use, and each of them has a login of their own.
#[test]
fn a_role_can_own_everything() {
    let Some(mut dock) = till() else { return };
    let id = gremlin::release::new_id().unwrap();
    let (login, role) = (format!("test_login_{id}"), format!("test_Owner_{id}"));
    let server = Address::parse(&dock.shelf.server).unwrap();
    let real = server.connect(Some(&dock.shelf.made[0])).unwrap();
    let logins = Logins { real, names: vec![login.clone(), format!("\"{role}\"")] };
    dock.real
        .batch_execute(&format!(
            "CREATE ROLE {login} LOGIN PASSWORD 'x'; CREATE ROLE \"{role}\"; GRANT \"{role}\" TO {login};
             GRANT USAGE ON SCHEMA raw, legacy TO \"{role}\"; GRANT SELECT ON ALL TABLES IN SCHEMA raw, legacy TO \"{role}\";"
        ))
        .unwrap();
    let profile = dock.lab.text("profiles.yml");
    let (dev, prod) = profile.split_once("prod: ").unwrap();
    let user = server.setting("user").unwrap_or("postgres");
    let prod = prod.replace(
        &format!("user: '{user}', password: \"{{{{ env_var('TILL_PASSWORD') }}}}\""),
        &format!("user: {login}, password: x, role: '\"{role}\"'"),
    );
    assert!(prod.contains(&login), "{prod}");
    dock.lab.write("profiles.yml", &format!("{dev}prod: {prod}"));

    let state = dock.rehearse(&to_prod());
    assert_eq!(state.stage, Stage::Blocked);
    let help = format!(
        "The login {role} isn't allowed to make a schema in production, and Gremlin needs one for the list of releases. To allow it: "
    );
    let grant =
        state.problems.iter().find_map(|problem| problem.strip_prefix(&help)?.strip_suffix('.')).unwrap_or_else(|| panic!("{state:#?}"));
    dock.real.batch_execute(grant).unwrap();
    dock.deploy();
    let owners = "SELECT string_agg(DISTINCT relowner::regrole::text, ' ') FROM pg_class WHERE relnamespace::regnamespace::text IN ('main', 'marts', 'history', 'lists')";
    assert_eq!(dock.ask(owners), format!("\"{role}\""));

    // dbt itself forgets who it is when something goes wrong before that, and then this is what a hook leaves behind.
    dock.real.batch_execute(&format!("ALTER TABLE main.runs OWNER TO {login}")).unwrap();
    let state = dock.rehearse(&to_prod());
    let help = format!("The login {role} can't change main.runs, because {login} owns that. To allow it: ");
    let give =
        state.problems.iter().find_map(|problem| problem.strip_prefix(&help)?.strip_suffix('.')).unwrap_or_else(|| panic!("{state:#?}"));
    dock.real.batch_execute(give).unwrap();
    dock.deploy();
    drop(dock.pad);
    drop(logins);
}
