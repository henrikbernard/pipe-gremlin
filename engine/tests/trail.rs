//! Breaks small real projects in one place each, and looks at whether Gremlin finds that place and says only what's true.

mod common;

use std::{fs, path::Path, sync::Arc};

use common::{project, run, write};
use duckdb::Connection;
use gremlin::{
    engine::Engine,
    floor::{Factory, RunRequest},
    rig::{Rig, Wish},
    trail::{Stop, Trail},
};
use tempfile::TempDir;

const ORDERS: &str = "id,customer_id,status,amount,ordered_at
1,1,paid,10,2026-01-01 08:00:00
2,2,paid,20,2026-01-02 08:00:00
3,1,open,30,2026-01-03 08:00:00
4,3,paid,40,2026-01-04 08:00:00
5,2,open,50,2026-01-05 08:00:00
6,3,paid,60,2026-01-06 08:00:00
7,1,paid,70,2026-01-07 08:00:00
8,2,paid,80,2026-01-08 08:00:00
";

const SCHEMA: &str = "models:
  - name: stg_orders
    columns:
      - {name: order_id, data_tests: [unique, not_null]}
      - {name: status, data_tests: [{accepted_values: {arguments: {values: [paid, open]}}}]}
      - {name: customer_id, data_tests: [{relationships: {arguments: {to: ref('stg_customers'), field: customer_id}}}]}
  - name: stg_customers
    columns:
      - {name: customer_id, data_tests: [unique]}
  - name: orders
    columns:
      - {name: order_id, data_tests: [unique]}
      - {name: customer_name, data_tests: [not_null]}
";

/// A shop with these files instead of the good ones.
fn shop(changed: &[(&str, &str)]) -> TempDir {
    let mut files = vec![
        ("raw/orders.csv", ORDERS),
        ("raw/customers.csv", "id,name,city\n1,Ann,Lund\n2,Bob,Oslo\n3,Cat,Bergen\n"),
        (
            "models/sources.yml",
            "sources:\n  - name: raw\n    meta: {external_location: \"raw/{name}.csv\"}\n    tables: [{name: orders}, {name: customers}]\n",
        ),
        ("models/stg_orders.sql", "select id as order_id, customer_id, status, amount, ordered_at from {{ source('raw', 'orders') }}"),
        ("models/stg_customers.sql", "select id as customer_id, name as customer_name, city from {{ source('raw', 'customers') }}"),
        (
            "models/orders.sql",
            "{{ config(materialized='table') }} select o.order_id, o.status, o.amount, c.customer_name, c.city
             from {{ ref('stg_orders') }} as o left join {{ ref('stg_customers') }} as c on o.customer_id = c.customer_id",
        ),
        ("models/revenue.sql", "{{ config(materialized='table') }} select city, sum(amount) as amount from {{ ref('orders') }} group by 1"),
        ("models/schema.yml", SCHEMA),
    ];
    for change in changed {
        files.retain(|(path, _)| path != &change.0);
        files.push(*change);
    }
    project(&files)
}

/// The checks on one column of a model.
fn checked(model: &str, column: &str, checks: &str) -> String {
    format!("models:\n  - name: {model}\n    columns:\n      - {{name: {column}, data_tests: [{checks}]}}\n")
}

/// A warehouse with raw tables in a DuckDB file, where every id is a number. The SQL breaks something in there.
fn warehouse(sql: &str, files: &[(&str, &str)]) -> TempDir {
    let sources = "sources:\n  - {name: raw, schema: main, database: shop, tables: [{name: orders}, {name: customers}, {name: lines}, {name: web}, {name: store}]}\n";
    let mut all = vec![("models/sources.yml", sources)];
    all.retain(|(path, _)| files.iter().all(|(other, _)| other != path));
    all.extend(files);
    let dir = project(&all);
    let raw = Connection::open(dir.path().join("shop.duckdb")).unwrap();
    raw.execute_batch(&format!(
        "CREATE TABLE orders AS SELECT i AS id, i % 200 AS cust, CASE WHEN i % 3 = 0 THEN 'open' ELSE 'paid' END AS st, i % 97 AS amount,
             TIMESTAMP '2026-01-01' + INTERVAL (i) MINUTE AS placed FROM range(5000) t(i);
         CREATE TABLE customers AS SELECT i AS id, 'name ' || i AS name, 'city ' || (i % 10) AS city FROM range(200) t(i);
         CREATE TABLE lines AS SELECT i // 3 AS order_id, i % 3 AS line, i % 50 AS product, 1.5 * (i % 7) AS price FROM range(15000) t(i);
         CREATE TABLE web AS SELECT i AS nr, 'w' || i AS code, i % 11 AS amount FROM range(1000) t(i);
         CREATE TABLE store AS SELECT i AS nr, 's' || i AS code, i % 13 AS amount FROM range(1000, 1500) t(i);
         {sql}"
    ))
    .unwrap();
    dir
}

/// Runs a project, and follows this.
fn trail(root: &Path, id: Option<&str>) -> Option<Trail> {
    let engine = Engine::open(root).unwrap();
    run(&engine, RunRequest::default());
    engine.trail(id).unwrap()
}

/// All of a trail: what's wrong, the way back with how many rows have it, who should have had it, where it starts, and the words.
fn text(trail: Option<&Trail>) -> String {
    let Some(trail) = trail else { return "nothing".into() };
    let stop = |stop: &Stop| match (&stop.column, stop.rows.zip(stop.total)) {
        (Some(column), Some((rows, total))) => format!("{}.{column} {rows}/{total}", stop.name),
        (Some(column), None) => format!("{}.{column}", stop.name),
        _ => stop.name.clone(),
    };
    let way = |stops: &[Stop]| stops.iter().map(stop).collect::<Vec<_>>().join(" < ");
    let mut lines = vec![trail.what.clone(), way(&trail.stops)];
    if !trail.lacks.is_empty() {
        lines.push(format!("not in {}", way(&trail.lacks)));
    }
    lines.push(format!("{} {}", if trail.found { "starts at" } else { "gets as far as" }, trail.cause));
    lines.extend(trail.said.iter().map(|line| format!("- {line}")));
    lines.join("\n")
}

fn tells(dir: &TempDir, id: Option<&str>, expected: &str) {
    is(trail(dir.path(), id).as_ref(), expected);
}

fn is(trail: Option<&Trail>, expected: &str) {
    let expected = expected.lines().map(str::trim).collect::<Vec<_>>().join("\n");
    let found = text(trail);
    assert!(found == expected, "This is what it says:\n{found}\n\nAnd this is what it should say:\n{expected}");
}

const ORDERS_WITH_NAMES: (&str, &str) = (
    "models/orders.sql",
    "{{ config(materialized='table') }} select o.id as order_id, o.cust as customer_no, c.name as customer_name, amount, o.placed
     from {{ source('raw', 'orders') }} o left join {{ source('raw', 'customers') }} c on o.cust = c.id",
);
const CUSTOMERS: (&str, &str) = ("models/customers.sql", "select id as customer_no, name from {{ source('raw', 'customers') }}");
const NUMBERS: (&str, &str) = (
    "models/schema.yml",
    "models:
  - name: orders
    columns:
      - {name: order_id, data_tests: [unique, not_null]}
      - {name: customer_no, data_tests: [{relationships: {arguments: {to: ref('customers'), field: customer_no}}}]}
      - {name: customer_name, data_tests: [not_null]}
",
);
const SALES: (&str, &str) = (
    "models/sales.sql",
    "select nr as sale, code, amount from {{ source('raw', 'web') }} union all select nr as sale, code, amount from {{ source('raw', 'store') }}",
);
const UNIQUE_SALES: (&str, &str) = ("models/schema.yml", "models: [{name: sales, columns: [{name: sale, data_tests: [unique]}]}]\n");
const POSITIVE: (&str, &str) =
    ("macros/positive.sql", "{% test positive(model, column_name) %}select * from {{ model }} where {{ column_name }} < 0{% endtest %}");
/// Checks on a raw table.
const RAW: (&str, &str) = (
    "models/sources.yml",
    "sources:
  - name: raw
    schema: main
    database: shop
    tables:
      - name: orders
        columns:
          - {name: st, data_tests: [not_null, {accepted_values: {arguments: {values: [paid, open]}}}]}
          - {name: id, data_tests: [unique]}
",
);

#[test]
fn finds_where_a_value_comes_from() {
    let dir = shop(&[]);
    tells(&dir, None, "nothing");
    let dir = shop(&[("raw/orders.csv", &(ORDERS.to_string() + "9,99,paid,90,2026-01-09 08:00:00\n"))]);
    tells(&dir, None, "relationships on stg_orders.customer_id
        stg_orders.customer_id 1/9 < raw.orders.customer_id 1/9
        not in stg_customers.customer_id < raw.customers.id
        starts at source.raw.orders
        - 1 row in stg_orders has a customer_id that stg_customers doesn't have: 99.
        - It comes from customer_id in raw.orders (raw/orders.csv), where 1 of the 9 rows has it. That row has ordered_at 2026-01-09 08:00:00.
        - raw.customers (raw/customers.csv) has no row for it. So either a row is missing there, or raw.orders (raw/orders.csv) is wrong.");
    let dir = shop(&[("raw/orders.csv", &(ORDERS.to_string() + "9,3,lost,90,2026-01-09 08:00:00\n"))]);
    tells(
        &dir,
        None,
        "accepted_values on stg_orders.status
        stg_orders.status 1/9 < raw.orders.status 1/9
        starts at source.raw.orders
        - 1 row in stg_orders has a status that isn't in the list: lost. The list has paid, open.
        - It comes from status in raw.orders (raw/orders.csv), where 1 of the 9 rows has it. That row has ordered_at 2026-01-09 08:00:00.
        - If it can be right, it belongs in the list in models/schema.yml. If not, raw.orders has it wrong.",
    );
    // Every order of Bob has a customer that a filter leaves out.
    let dir = shop(&[(
        "models/stg_customers.sql",
        "select id as customer_id, name as customer_name, city from {{ source('raw', 'customers') }} where name <> 'Bob'",
    )]);
    tells(&dir, None, "relationships on stg_orders.customer_id
        stg_orders.customer_id 3/8 < raw.orders.customer_id 3/8
        not in stg_customers.customer_id < raw.customers.id
        starts at model.stg_customers
        - 3 rows in stg_orders have a customer_id that stg_customers doesn't have: 2.
        - It comes from customer_id in raw.orders (raw/orders.csv), where 3 of the 8 rows have it. The first one has ordered_at 2026-01-02 08:00:00.
        - raw.customers (raw/customers.csv) does have it, but stg_customers leaves it out.");
    // The same city, written differently.
    let dir = shop(&[
        (
            "raw/orders.csv",
            &ORDERS
                .replace(",2,paid", ",oslo,paid")
                .replace(",2,open", ",oslo,open")
                .replace(",1,", ",Lund,")
                .replace(",3,", ",Bergen,")
                .replace("customer_id", "city"),
        ),
        ("models/stg_orders.sql", "select id as order_id, city, status, amount, ordered_at from {{ source('raw', 'orders') }}"),
        ("models/orders.sql", "select order_id, city, amount from {{ ref('stg_orders') }}"),
        ("models/schema.yml", &checked("stg_orders", "city", "{relationships: {arguments: {to: ref('stg_customers'), field: city}}}")),
    ]);
    tells(&dir, None, "relationships on stg_orders.city
        stg_orders.city 3/8 < raw.orders.city 3/8
        not in stg_customers.city
        starts at source.raw.orders
        - 3 rows in stg_orders have a city that stg_customers doesn't have: oslo.
        - It comes from city in raw.orders (raw/orders.csv), where 3 of the 8 rows have it. The first one has ordered_at 2026-01-02 08:00:00.
        - stg_customers does have Oslo, so only the way it's written is different: capitals or spaces.");
    // The model makes something else of it, or makes it up.
    let dir = shop(&[
        (
            "models/stg_orders.sql",
            "select id as order_id, customer_id, upper(trim(status)) as status, amount, ordered_at from {{ source('raw', 'orders') }}",
        ),
        ("models/schema.yml", &checked("stg_orders", "status", "{accepted_values: {arguments: {values: [PAID]}}}")),
    ]);
    tells(&dir, None, "accepted_values on stg_orders.status
        stg_orders.status 2/8 < raw.orders.status 2/8
        starts at source.raw.orders
        - 2 rows in stg_orders have a status that isn't in the list: OPEN. The list has PAID.
        - It comes from status in raw.orders (raw/orders.csv), where 2 of the 8 rows have it. The first one has ordered_at 2026-01-03 08:00:00.
        - There, it's written as open.
        - If it can be right, it belongs in the list in models/schema.yml. If not, raw.orders has it wrong.");
    let dir = shop(&[(
        "models/stg_orders.sql",
        "select id as order_id, customer_id, case when amount > 60 then 'big' else status end as status, amount, ordered_at from {{ source('raw', 'orders') }}",
    )]);
    tells(
        &dir,
        None,
        "accepted_values on stg_orders.status
        stg_orders.status 2/8
        starts at model.stg_orders
        - 2 rows in stg_orders have a status that isn't in the list: big. The list has paid, open.
        - stg_orders makes it itself, out of status and amount. See models/stg_orders.sql.
        - If it can be right, it belongs in the list in models/schema.yml. If not, stg_orders has it wrong.",
    );
}

#[test]
fn finds_it_when_every_id_is_a_number() {
    let dir = warehouse(
        "",
        &[
            ORDERS_WITH_NAMES,
            ("models/customers.sql", "select id as customer_no, name from {{ source('raw', 'customers') }} where name <> 'name 7'"),
            NUMBERS,
        ],
    );
    tells(
        &dir,
        None,
        "relationships on orders.customer_no
        orders.customer_no 25/5000 < raw.orders.cust 25/5000
        not in customers.customer_no < raw.customers.id
        starts at model.customers
        - 25 rows in orders have a customer_no that customers doesn't have: 7.
        - It comes from cust in raw.orders, where 25 of the 5,000 rows have it. The first one has placed 2026-01-01 00:07:00.
        - raw.customers does have it, but customers leaves it out.",
    );
    let dir = warehouse("DELETE FROM customers WHERE id IN (7, 8);", &[ORDERS_WITH_NAMES, CUSTOMERS, NUMBERS]);
    tells(
        &dir,
        None,
        "relationships on orders.customer_no
        orders.customer_no 50/5000 < raw.orders.cust 50/5000
        not in customers.customer_no < raw.customers.id
        starts at source.raw.orders
        - 50 rows in orders have a customer_no that customers doesn't have: 7, 8.
        - They come from cust in raw.orders, where 50 of the 5,000 rows have them. The first one has placed 2026-01-01 00:07:00.
        - raw.customers has no row for them. So either some rows are missing there, or raw.orders is wrong.",
    );
    let dir = warehouse("DELETE FROM customers WHERE id IN (7, 8);", &[ORDERS_WITH_NAMES, CUSTOMERS, NUMBERS]);
    tells(
        &dir,
        Some("test.not_null_orders_customer_name"),
        "not_null on orders.customer_name
        orders.customer_name 50/5000 < raw.orders.cust 50/5000
        not in raw.customers.id
        starts at source.raw.orders
        - 50 rows in orders have no customer_name.
        - orders looks up customer_name in raw.customers by cust = id, and there's no row for 7, 8 there.
        - They come from cust in raw.orders, where 50 of the 5,000 rows have them. The first one has placed 2026-01-01 00:07:00.
        - raw.customers has no row for them. So either some rows are missing there, or raw.orders is wrong.",
    );
    let dir = warehouse("INSERT INTO customers VALUES (7, 'name 7b', 'city 7');", &[ORDERS_WITH_NAMES, CUSTOMERS, NUMBERS]);
    tells(
        &dir,
        None,
        "unique on orders.order_id
        orders.order_id 50/5025 < raw.customers.id 2/201
        starts at source.raw.customers
        - 25 values of order_id are in orders more than once: 1007, 1207, 1407 and 22 more.
        - orders puts raw.orders together with raw.customers by cust = id, and that has more than one row for 7.
        - It's already in raw.customers more than once. Those rows aren't the same: they have another name.",
    );
}

#[test]
fn finds_rows_that_are_there_twice() {
    let dir = shop(&[("raw/orders.csv", &(ORDERS.to_string() + "8,2,paid,80,2026-01-08 08:00:00\n"))]);
    tells(
        &dir,
        None,
        "unique on stg_orders.order_id
        stg_orders.order_id 2/9 < raw.orders.id 2/9
        starts at source.raw.orders
        - order_id 8 is in stg_orders more than once.
        - It's already in raw.orders (raw/orders.csv) more than once. Those rows are exactly the same.",
    );
    let dir = shop(&[("raw/orders.csv", &(ORDERS.to_string() + "8,2,open,85,2026-01-08 09:00:00\n"))]);
    tells(&dir, None, "unique on stg_orders.order_id
        stg_orders.order_id 2/9 < raw.orders.id 2/9
        starts at source.raw.orders
        - order_id 8 is in stg_orders more than once.
        - It's already in raw.orders (raw/orders.csv) more than once. Those rows aren't the same: they have another status, amount, ordered_at.");
    // Only the last table has a check, and there it looks like something else.
    let dir = shop(&[
        ("raw/customers.csv", "id,name,city\n1,Ann,Lund\n2,Bob,Oslo\n2,Bobby,Oslo\n3,Cat,Bergen\n"),
        ("models/schema.yml", &checked("orders", "order_id", "unique")),
    ]);
    tells(
        &dir,
        None,
        "unique on orders.order_id
        orders.order_id 6/11 < stg_customers.customer_id 2/4 < raw.customers.id 2/4
        starts at source.raw.customers
        - 3 values of order_id are in orders more than once: 2, 5, 8.
        - orders puts stg_orders together with stg_customers by customer_id, and that has more than one row for 2.
        - It's already in raw.customers (raw/customers.csv) more than once. Those rows aren't the same: they have another name.",
    );
    // Two columns say together which line it is.
    let dir = warehouse(
        "INSERT INTO lines VALUES (70, 1, 3, 4.5);",
        &[
            (
                "models/order_lines.sql",
                "select order_id, line, price, order_id || '-' || line as line_key from {{ source('raw', 'lines') }}",
            ),
            ("models/schema.yml", &checked("order_lines", "line_key", "unique")),
        ],
    );
    tells(
        &dir,
        None,
        "unique on order_lines.line_key
        order_lines.line_key 2/15001 < raw.lines.order_id, line 2/15001
        starts at source.raw.lines
        - line_key 70-1 is in order_lines more than once.
        - order_lines makes line_key from order_id and line.
        - Together, those are already in raw.lines more than once. Those rows aren't the same: they have another product, price.",
    );
    // The newest version of every order, but one has two of those.
    let dir = warehouse(
        "INSERT INTO orders SELECT id, cust, 'lost', amount, placed FROM orders WHERE id = 70;",
        &[
            (
                "models/orders.sql",
                "select id as order_id, st from {{ source('raw', 'orders') }} qualify rank() over (partition by id order by placed desc) = 1",
            ),
            ("models/schema.yml", &checked("orders", "order_id", "unique")),
        ],
    );
    tells(
        &dir,
        None,
        "unique on orders.order_id
        orders.order_id 2/5001 < raw.orders.id 2/5001
        starts at source.raw.orders
        - order_id 70 is in orders more than once.
        - It's already in raw.orders more than once. Those rows aren't the same: they have another st.",
    );
}

#[test]
fn finds_out_how_a_model_makes_rows_double() {
    // A union, with the same number in both.
    let dir = warehouse("INSERT INTO store VALUES (5, 's5', 1), (6, 's6', 1);", &[SALES, UNIQUE_SALES]);
    tells(
        &dir,
        None,
        "unique on sales.sale
        sales.sale 4/1502
        starts at model.sales
        - 2 values of sale are in sales more than once: 5, 6.
        - 5, 6 are in both raw.web and raw.store, and sales has the rows of both.",
    );
    // And with a number that one of them has twice.
    let dir = warehouse("INSERT INTO store VALUES (1005, 's5', 1);", &[SALES, UNIQUE_SALES]);
    tells(
        &dir,
        None,
        "unique on sales.sale
        sales.sale 2/1501 < raw.store.nr 2/501
        starts at source.raw.store
        - sale 1005 is in sales more than once.
        - It's already in raw.store more than once. Those rows aren't the same: they have another code, amount.",
    );
    // An order has several lines.
    let dir = warehouse(
        "",
        &[
            (
                "models/orders.sql",
                "select o.id as order_id, o.st, l.price from {{ source('raw', 'orders') }} o join {{ source('raw', 'lines') }} l on l.order_id = o.id",
            ),
            ("models/schema.yml", &checked("orders", "order_id", "unique")),
        ],
    );
    tells(&dir, None, "unique on orders.order_id
        orders.order_id 15000/15000
        starts at model.orders
        - 5,000 values of order_id are in orders more than once: 0, 1, 10 and 4,997 more.
        - orders puts raw.orders together with raw.lines by id = order_id, and that has several rows for most of them. So everything is there once for each of those.");
    // Only the first line, but one order has two of those.
    let dir = warehouse(
        "INSERT INTO lines VALUES (70, 0, 3, 4.5);",
        &[
            (
                "models/orders.sql",
                "select o.id as order_id, o.st, l.price from {{ source('raw', 'orders') }} o left join {{ source('raw', 'lines') }} l on l.order_id = o.id and l.line = 0",
            ),
            ("models/schema.yml", &checked("orders", "order_id", "unique")),
        ],
    );
    tells(&dir, None, "unique on orders.order_id
        orders.order_id 2/5001
        starts at model.orders
        - order_id 70 is in orders more than once.
        - orders puts raw.orders together with raw.lines by id = order_id, and that has several rows for most of them. It mostly takes one of those, but not for 70. See models/orders.sql.");
}

#[test]
fn finds_out_why_something_is_empty() {
    let dir = shop(&[("raw/orders.csv", &(ORDERS.to_string() + ",2,open,85,2026-01-08 09:00:00\n"))]);
    tells(
        &dir,
        None,
        "not_null on stg_orders.order_id
        stg_orders.order_id 1/9 < raw.orders.id 1/9
        starts at source.raw.orders
        - 1 row in stg_orders has no order_id.
        - id is already empty in raw.orders (raw/orders.csv), in 1 of the 9 rows. That row has ordered_at 2026-01-08 09:00:00.",
    );
    // The name of a customer, seen in every order.
    let dir = shop(&[("raw/customers.csv", "id,name,city\n1,Ann,Lund\n2,,Oslo\n3,Cat,Bergen\n")]);
    tells(
        &dir,
        None,
        "not_null on orders.customer_name
        orders.customer_name 3/8 < stg_customers.customer_name 1/3 < raw.customers.name 1/3
        starts at source.raw.customers
        - 3 rows in orders have no customer_name.
        - name is already empty in raw.customers (raw/customers.csv), in 1 of the 3 rows.",
    );
    // An order of someone who isn't there, and one of nobody.
    let dir = shop(&[
        ("raw/orders.csv", &(ORDERS.to_string() + "9,99,paid,90,2026-01-09 08:00:00\n")),
        ("models/schema.yml", &checked("orders", "customer_name", "not_null")),
    ]);
    tells(&dir, None, "not_null on orders.customer_name
        orders.customer_name 1/9 < stg_orders.customer_id 1/9 < raw.orders.customer_id 1/9
        not in stg_customers.customer_id < raw.customers.id
        starts at source.raw.orders
        - 1 row in orders has no customer_name.
        - orders looks up customer_name in stg_customers by customer_id, and there's no row for 99 there.
        - It comes from customer_id in raw.orders (raw/orders.csv), where 1 of the 9 rows has it. That row has ordered_at 2026-01-09 08:00:00.
        - raw.customers (raw/customers.csv) has no row for it. So either a row is missing there, or raw.orders (raw/orders.csv) is wrong.");
    let dir = shop(&[("raw/orders.csv", &(ORDERS.to_string() + "9,,paid,90,2026-01-09 08:00:00\n"))]);
    tells(
        &dir,
        None,
        "not_null on orders.customer_name
        orders.customer_name 1/9 < stg_orders.customer_id 1/9 < raw.orders.customer_id 1/9
        starts at source.raw.orders
        - 1 row in orders has no customer_name.
        - orders looks up customer_name in stg_customers by customer_id, and for these rows there's no customer_id to look with.
        - customer_id is already empty in raw.orders (raw/orders.csv), in 1 of the 9 rows. That row has ordered_at 2026-01-09 08:00:00.",
    );
    // The same, but it isn't clear any more which orders those are.
    let dir = shop(&[
        ("raw/orders.csv", &(ORDERS.to_string() + "9,99,paid,90,2026-01-09 08:00:00\n")),
        (
            "models/by_city.sql",
            "select c.city, sum(o.amount) as total from {{ ref('stg_orders') }} as o left join {{ ref('stg_customers') }} as c using (customer_id) group by 1",
        ),
        ("models/schema.yml", &checked("by_city", "city", "not_null")),
    ]);
    tells(&dir, None, "not_null on by_city.city
        by_city.city 1/4 < stg_orders.customer_id 1/9 < raw.orders.customer_id 1/9
        not in stg_customers.customer_id < raw.customers.id
        starts at source.raw.orders
        - 1 row in by_city has no city.
        - by_city looks up city in stg_customers by customer_id, and there's no row for 99 there.
        - It comes from customer_id in raw.orders (raw/orders.csv), where 1 of the 9 rows has it. That row has ordered_at 2026-01-09 08:00:00.
        - raw.customers (raw/customers.csv) has no row for it. So either a row is missing there, or raw.orders (raw/orders.csv) is wrong.");
    // The model does it itself.
    let dir = shop(&[
        (
            "models/stg_orders.sql",
            "select id as order_id, nullif(customer_id, 2) as customer_id, status, amount, ordered_at from {{ source('raw', 'orders') }}",
        ),
        ("models/schema.yml", &checked("stg_orders", "customer_id", "not_null")),
    ]);
    tells(
        &dir,
        None,
        "not_null on stg_orders.customer_id
        stg_orders.customer_id 3/8
        starts at model.stg_orders
        - 3 rows in stg_orders have no customer_id.
        - stg_orders makes customer_id itself, and leaves it empty for these rows. See models/stg_orders.sql.",
    );
    // One of the two tables in a union.
    let dir =
        warehouse("INSERT INTO store VALUES (1505, 's5', NULL);", &[SALES, ("models/schema.yml", &checked("sales", "amount", "not_null"))]);
    tells(
        &dir,
        None,
        "not_null on sales.amount
        sales.amount 1/1501 < raw.store.amount 1/501
        starts at source.raw.store
        - 1 row in sales has no amount.
        - amount is already empty in raw.store, in 1 of the 501 rows.",
    );
}

#[test]
fn reads_why_something_cant_be_built() {
    let dir = shop(&[("models/stg_orders.sql", "select ids as order_id, status from {{ source('raw', 'orders') }}")]);
    tells(&dir, None, "stg_orders can't be built
        stg_orders
        starts at model.stg_orders
        - stg_orders can't be built. Binder Error: Referenced column \"ids\" not found in FROM clause! Candidate bindings: \"id\", \"status\"");
    // A view only does its work when a table reads it, and that's where it goes wrong.
    let dir = shop(&[
        ("raw/orders.csv", &ORDERS.replace(",50,", ",5O,")),
        (
            "models/stg_orders.sql",
            "select id as order_id, customer_id, status, cast(amount as integer) as amount, ordered_at from {{ source('raw', 'orders') }}",
        ),
        ("models/schema.yml", "models: []\n"),
    ]);
    tells(&dir, None, "orders can't be built
        orders < stg_orders < raw.orders.amount 1/8
        starts at source.raw.orders
        - orders can't be built. Conversion Error: CSV Error on Line: 6 Error when converting column \"amount\". Could not convert string \"5O\" to 'INTEGER'
        - That goes wrong in stg_orders, which only does its work when something reads it.
        - It comes from amount in raw.orders (raw/orders.csv), where 1 of the 8 rows has it. That row has ordered_at 2026-01-05 08:00:00.");
    let dir = shop(&[
        ("raw/orders.csv", &ORDERS.replace("2026-01-05 08:00:00", "yesterday")),
        (
            "models/stg_orders.sql",
            "{{ config(materialized='table') }} select id as order_id, customer_id, status, amount, ordered_at::timestamp as ordered_at from {{ source('raw', 'orders') }}",
        ),
    ]);
    tells(&dir, None, "stg_orders can't be built
        stg_orders < raw.orders.ordered_at 1/8
        starts at source.raw.orders
        - stg_orders can't be built. Conversion Error: CSV Error on Line: 6 Error when converting column \"ordered_at\". Could not convert string \"yesterday\" to 'TIMESTAMP'
        - It comes from ordered_at in raw.orders (raw/orders.csv), where 1 of the 8 rows has it.");
}

#[test]
fn follows_a_check_of_your_own() {
    // A query of its own, that gives back the rows.
    let dir = shop(&[
        ("raw/orders.csv", &ORDERS.replace(",50,", ",-50,")),
        ("tests/no_negatives.sql", "select * from {{ ref('orders') }} where amount < 0"),
    ]);
    tells(
        &dir,
        None,
        "no_negatives on orders
        orders < stg_orders.amount 1/8 < raw.orders.amount 1/8
        gets as far as model.orders
        - no_negatives on orders found 1 row.
        - It's made from 1 row in raw.orders (raw/orders.csv).",
    );
    // One that only gives back a number.
    let dir = shop(&[("tests/enough.sql", "select 1 as x where (select count(*) from {{ ref('orders') }}) < 1000")]);
    tells(
        &dir,
        None,
        "enough on orders
        orders
        gets as far as model.orders
        - enough on orders found 1 row.",
    );
    // One for a column, and one for something that was added up.
    let dir = shop(&[
        ("raw/orders.csv", &ORDERS.replace(",50,", ",-50,")),
        POSITIVE,
        ("models/schema.yml", &checked("orders", "amount", "positive")),
    ]);
    tells(
        &dir,
        None,
        "positive on orders.amount
        orders.amount 1/8 < stg_orders.amount 1/8 < raw.orders.amount 1/8
        starts at source.raw.orders
        - positive on orders.amount found 1 row, with amount -50.
        - It comes from amount in raw.orders (raw/orders.csv), where 1 of the 8 rows has it. That row has ordered_at 2026-01-05 08:00:00.",
    );
    let dir = warehouse(
        "INSERT INTO orders VALUES (6000, 7, 'paid', -100000, '2026-05-05');",
        &[
            (
                "models/per_customer.sql",
                "{{ config(materialized='table') }} select cust, sum(amount) as total, count(*) as n from {{ source('raw', 'orders') }} group by 1",
            ),
            POSITIVE,
            ("models/schema.yml", &checked("per_customer", "total", "positive")),
        ],
    );
    tells(
        &dir,
        None,
        "positive on per_customer.total
        per_customer.total 1/200 < raw.orders.cust 26/5001
        starts at model.per_customer
        - positive on per_customer.total found 1 row, with total -98995.
        - per_customer makes it itself, out of amount. See models/per_customer.sql.
        - It's made from 26 rows in raw.orders, with amount from -100000 to 91.",
    );
    // Most of these have nothing in that column. So what the others have there isn't what it's about.
    let lost = "INSERT INTO web SELECT i, CASE WHEN i < 5002 THEN 'x' END, -1 FROM range(5000, 5012) t(i);";
    let files = [
        ("macros/odd.sql", "{% test odd(model, column_name) %}select * from {{ model }} where amount < 0{% endtest %}"),
        ("models/m.sql", "{{ config(materialized='table') }} select nr, code, amount from {{ source('raw', 'web') }}"),
        ("models/schema.yml", &checked("m", "code", "odd")),
    ];
    let found = trail(warehouse(lost, &files).path(), None).unwrap();
    assert_eq!(found.said, ["odd on m.code found 12 rows, and 10 of them have no code.", "They're made from 12 rows in raw.web."]);
}

/// A model with this SQL on raw tables with these rows, and what the trail says about a check on one of its columns.
fn model(tables: &[(&str, &str)], sql: &str, column: &str, check: &str) -> String {
    let dir = one_model(tables, sql, column, check);
    text(trail(dir.path(), None).as_ref())
}

fn one_model(tables: &[(&str, &str)], sql: &str, column: &str, check: &str) -> TempDir {
    let names: Vec<String> = tables.iter().map(|(name, _)| format!("{{name: {name}}}")).collect();
    let sources =
        format!("sources:\n  - name: raw\n    meta: {{external_location: \"raw/{{name}}.csv\"}}\n    tables: [{}]\n", names.join(", "));
    let paths: Vec<String> = tables.iter().map(|(name, _)| format!("raw/{name}.csv")).collect();
    let checks = checked("m", column, check);
    let mut files = vec![("models/sources.yml", sources.as_str()), ("models/m.sql", sql), ("models/schema.yml", &checks), POSITIVE];
    files.extend(paths.iter().map(String::as_str).zip(tables.iter().map(|(_, rows)| *rows)));
    project(&files)
}

fn listed(values: &str) -> String {
    format!("{{accepted_values: {{arguments: {{values: [{values}]}}}}}}")
}

fn says(found: &str, expected: &str) {
    let expected = expected.lines().map(str::trim).collect::<Vec<_>>().join("\n");
    assert!(found == expected, "This is what it says:\n{found}\n\nAnd this is what it should say:\n{expected}");
}

#[test]
fn never_blames_something_that_only_looks_like_it() {
    // One of them is in the raw data, and the model makes the other one up.
    says(
        &model(
            &[("a", "id,code\n1,X\n2,ok\n3,ok\n")],
            "select id, case when id = 2 then 'Y' else code end as code from {{ source('raw', 'a') }}",
            "code",
            &listed("ok"),
        ),
        "accepted_values on m.code
         m.code 2/3 < raw.a.code 1/3
         gets as far as source.raw.a
         - 2 rows in m have a code that isn't in the list: X, Y. The list has ok.
         - Some of them come from code in raw.a (raw/a.csv), where 1 of the 3 rows has one of those.
         - For 1 of the 2 rows in m, I can't see where it comes from.
         - If they can be right, they belong in the list in models/schema.yml. If not, raw.a has it wrong.",
    );
    // Another row does have the value, but that one isn't in the model.
    for sql in [
        "select id, 'X' as code from {{ source('raw', 'a') }} where id = 1",
        "select id as nr, 'X' as code from {{ source('raw', 'a') }} where id = 1",
        "select id, case when id = 1 then 'X' else code end as code from {{ source('raw', 'a') }} where id < 2",
    ] {
        let found = model(&[("a", "id,code\n1,ok\n2,X\n3,ok\n")], sql, "code", &listed("ok"));
        assert!(found.contains("starts at model.m\n") && found.contains("- m makes it itself"), "{sql}\n{found}");
    }
    // But a model can also take it from the row before.
    says(
        &model(
            &[("a", "id,code\n1,ok\n2,X\n3,ok\n")],
            "select id, lag(code) over (order by id) as before from {{ source('raw', 'a') }}",
            "before",
            &listed("ok"),
        ),
        "accepted_values on m.before
         m.before 1/3 < raw.a.code 1/3
         starts at source.raw.a
         - 1 row in m has a before that isn't in the list: X. The list has ok.
         - It comes from code in raw.a (raw/a.csv), where 1 of the 3 rows has it.
         - If it can be right, it belongs in the list in models/schema.yml. If not, raw.a has it wrong.",
    );
    // The model writes something in another way, and only then it's wrong.
    says(
        &model(&[("a", "id,code\n1,ok\n2,ok\n")], "select id, upper(code) as code from {{ source('raw', 'a') }}", "code", &listed("ok")),
        "accepted_values on m.code
         m.code 2/2
         starts at model.m
         - 2 rows in m have a code that isn't in the list: OK. The list has ok.
         - In raw.a (raw/a.csv), code says ok, and that would be fine. m writes it in another way. See models/m.sql.",
    );
    // A number that's in the raw data by accident. This one was added up.
    says(
        &model(
            &[("a", "id,region,amount\n1,east,10\n2,east,-15\n3,west,-5\n4,west,20\n5,north,7\n")],
            "{{ config(materialized='table') }} select region, sum(amount) as amount from {{ source('raw', 'a') }} group by 1",
            "amount",
            "positive",
        ),
        "positive on m.amount
         m.amount 1/3 < raw.a.region 2/5
         starts at model.m
         - positive on m.amount found 1 row, with amount -5.
         - m makes it itself. See models/m.sql.
         - It's made from 2 rows in raw.a (raw/a.csv), with amount from -15 to 10.",
    );
}

#[test]
fn never_blames_another_empty_row() {
    let nulls = "select nullif(code, 'bad') as code from {{ source('raw', 'a') }} where code is not null";
    // Nothing says which row it is.
    says(
        &model(&[("a", "code\nbad\n\"\"\nok\nfine\n")], nulls, "code", "not_null"),
        "not_null on m.code
         m.code 1/3
         gets as far as model.m
         - 1 row in m has no code.
         - Some rows have no code in raw.a (raw/a.csv) either, but I can't tell whether these were made from those. See models/m.sql.",
    );
    // Here, something does.
    says(
        &model(&[("a", "id,code\n1,bad\n2,\n3,ok\n")], &nulls.replace("nullif", "id as nr, nullif"), "code", "not_null"),
        "not_null on m.code
         m.code 1/2
         starts at model.m
         - 1 row in m has no code.
         - m makes code itself, and leaves it empty for these rows. See models/m.sql.",
    );
    // All the rows that it adds up are empty.
    says(
        &model(
            &[("a", "id,region,amount\n1,east,10\n2,east,\n3,west,\n4,west,\n5,north,7\n")],
            "select region, sum(amount) as total from {{ source('raw', 'a') }} group by 1",
            "total",
            "not_null",
        ),
        "not_null on m.total
         m.total 1/3 < raw.a.amount 3/5
         starts at source.raw.a
         - 1 row in m has no total.
         - amount is already empty in raw.a (raw/a.csv), in 3 of the 5 rows.",
    );
    // A customer that isn't there is left out. The model itself leaves out the name of another one.
    says(
        &model(
            &[("a", "id,customer\n1,1\n2,2\n3,99\n"), ("b", "id,name\n1,Ann\n2,Bob\n")],
            "select case when b.id = 2 then null else b.name end as name, count(*) as n
             from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on a.customer = b.id where b.id is not null group by 1",
            "name",
            "not_null",
        ),
        "not_null on m.name
         m.name 1/2 < raw.a.customer 1/3
         not in raw.b.id
         gets as far as source.raw.a
         - 1 row in m has no name.
         - m looks up name in raw.b by customer = id, and there's no row for 99 there.
         - It comes from customer in raw.a (raw/a.csv), where 1 of the 3 rows has it.
         - raw.b (raw/b.csv) has no row for it. So either a row is missing there, or raw.a (raw/a.csv) is wrong.
         - But I can't tell whether that's why name is empty here.",
    );
    // One without a name has nothing to do with it. And both have a region, but the model doesn't put them together by that.
    says(
        &model(
            &[
                ("a", "id,customer,region\n1,1,7\n2,2,8\n3,99,8\n4,2,7\n"),
                ("b", "id,name,region\n1,Ann,7\n2,Bob,7\n3,,8\n"),
                ("c", "region,label\n7,east\n8,west\n"),
            ],
            "select a.id as nr, r.label, b.name from {{ source('raw', 'a') }} a
             join {{ source('raw', 'c') }} r on a.region = r.region left join {{ source('raw', 'b') }} b on a.customer = b.id",
            "name",
            "not_null",
        ),
        "not_null on m.name
         m.name 1/4 < raw.a.customer 1/4
         not in raw.b.id
         starts at source.raw.a
         - 1 row in m has no name.
         - m looks up name in raw.b by customer = id, and there's no row for 99 there.
         - It comes from customer in raw.a (raw/a.csv), where 1 of the 4 rows has it.
         - raw.b (raw/b.csv) has no row for it. So either a row is missing there, or raw.a (raw/a.csv) is wrong.",
    );
    // What's in there doesn't have to be a number.
    says(
        &model(
            &[("a", "id,customer\n1,1\n2,2\n3,99\n"), ("b", "code,name\n1,Ann\n2,Bob\nnobody,Cat\n")],
            "select a.id, b.name from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on a.customer = try_cast(b.code as int)",
            "name",
            "not_null",
        ),
        "not_null on m.name
         m.name 1/3 < raw.a.customer 1/3
         not in raw.b.code
         starts at source.raw.a
         - 1 row in m has no name.
         - m looks up name in raw.b by customer = code, and there's no row for 99 there.
         - It comes from customer in raw.a (raw/a.csv), where 1 of the 3 rows has it.
         - raw.b (raw/b.csv) has no row for it. So either a row is missing there, or raw.a (raw/a.csv) is wrong.",
    );
}

#[test]
fn never_blames_other_double_rows() {
    // The double ones are left out.
    says(
        &model(
            &[("a", "code\nab\nac\nz\nz\n")],
            "select left(code, 1) as k from {{ source('raw', 'a') }} where code <> 'z'",
            "k",
            "unique",
        ),
        "unique on m.k
         m.k 2/2
         starts at model.m
         - k a is in m more than once.
         - m makes k itself, out of code, and gives several rows the same one. See models/m.sql.",
    );
    // These are two different texts, and the model makes one number out of them.
    says(
        &model(
            &[("a", "code\n01\n1\n2\n3\nx\n")],
            "select try_cast(nullif(code, 'x') as integer) as nr from {{ source('raw', 'a') }}",
            "nr",
            "unique",
        ),
        "unique on m.nr
         m.nr 2/5
         starts at model.m
         - nr 1 is in m more than once.
         - m makes nr itself, out of code, and gives several rows the same one. See models/m.sql.",
    );
    // Both tables have it, but only the first one is in there, three times.
    says(
        &model(
            &[("a", "id\n1\n2\n"), ("b", "id\n1\n3\n")],
            "select id from {{ source('raw', 'a') }} cross join range(3) union all select id from {{ source('raw', 'b') }} where false",
            "id",
            "unique",
        ),
        "unique on m.id
         m.id 6/6
         starts at model.m
         - 2 values of id are in m more than once: 1, 2.
         - raw.a (raw/a.csv) has them only once, but m gives several rows the same id. See models/m.sql.",
    );
    // An order usually has several events, and the model knows what to do with those. It doesn't with two payments.
    says(
        &model(
            &[("a", "id\n1\n2\n3\n"), ("events", "a_id,n\n1,1\n1,2\n2,1\n2,2\n3,1\n3,2\n"), ("pays", "a_id,amount\n1,10\n2,20\n2,30\n3,40\n")],
            "with e as (select a_id, max(n) as n from {{ source('raw', 'events') }} group by 1)
             select a.id, e.n, p.amount from {{ source('raw', 'a') }} a join e on e.a_id = a.id join {{ source('raw', 'pays') }} p on p.a_id = a.id
             -- there's no union here",
            "id",
            "unique",
        ),
        "unique on m.id
         m.id 2/4 < raw.pays.a_id 2/4
         starts at source.raw.pays
         - id 2 is in m more than once.
         - m puts raw.a together with raw.pays by id = a_id, and that has more than one row for 2.
         - It's already in raw.pays (raw/pays.csv) more than once. Those rows aren't the same: they have another amount.",
    );
    // One of these ten is only double in the model.
    let twice: String = (1..=9).flat_map(|i| [i, i]).chain(10..40).map(|i| format!("{i}\n")).collect();
    says(
        &model(&[("a", &format!("id\n{twice}"))], "select id from {{ source('raw', 'a') }} union all select 10", "id", "unique"),
        "unique on m.id
         m.id 20/49 < raw.a.id 18/48
         starts at source.raw.a
         - 10 values of id are in m more than once: 1, 10, 2 and 7 more.
         - Nearly all of them are already in raw.a (raw/a.csv) more than once. Those rows are exactly the same.",
    );
}

#[test]
fn never_mixes_up_what_is_missing() {
    // One of the customers is left out, and the other one was never there.
    let dir = shop(&[
        ("raw/orders.csv", &(ORDERS.to_string() + "9,99,paid,90,2026-01-09 08:00:00\n")),
        (
            "models/stg_customers.sql",
            "select id as customer_id, name as customer_name, city from {{ source('raw', 'customers') }} where name <> 'Bob'",
        ),
    ]);
    tells(&dir, None, "relationships on stg_orders.customer_id
        stg_orders.customer_id 4/9 < raw.orders.customer_id 4/9
        not in stg_customers.customer_id < raw.customers.id
        gets as far as source.raw.orders
        - 4 rows in stg_orders have a customer_id that stg_customers doesn't have: 2, 99.
        - They come from customer_id in raw.orders (raw/orders.csv), where 4 of the 9 rows have them. The first one has ordered_at 2026-01-02 08:00:00.
        - raw.customers (raw/customers.csv) does have 1 of them, but stg_customers leaves that one out. The others aren't there either.");
    // One of the cities is only written in another way.
    let orders = "id,city\n1,Lund\n2,oslo\n3,Atlantis\n";
    let dir = shop(&[
        ("raw/orders.csv", orders),
        ("models/stg_orders.sql", "select id as order_id, city from {{ source('raw', 'orders') }}"),
        ("models/orders.sql", "select order_id, city, 1 as amount from {{ ref('stg_orders') }}"),
        ("models/schema.yml", &checked("stg_orders", "city", "{relationships: {arguments: {to: ref('stg_customers'), field: city}}}")),
    ]);
    tells(&dir, None, "relationships on stg_orders.city
        stg_orders.city 2/3 < raw.orders.city 2/3
        not in stg_customers.city < raw.customers.city
        starts at source.raw.orders
        - 2 rows in stg_orders have a city that stg_customers doesn't have: Atlantis, oslo.
        - They come from city in raw.orders (raw/orders.csv), where 2 of the 3 rows have them.
        - stg_customers has 1 of them with other capitals or spaces, such as Oslo.
        - raw.customers (raw/customers.csv) has no row for them. So either some rows are missing there, or raw.orders (raw/orders.csv) is wrong.");
}

#[test]
fn never_takes_the_wrong_text_for_what_went_wrong() {
    // This one only says which rows it's about. The text that can't be read is another one, in small letters.
    let found = model(
        &[("a", "id,flag,payload\n1,bad,BAD\n2,ok,BAD\n")],
        "{{ config(materialized='table') }} select id, cast(case when flag = 'bad' then lower(payload) else '0' end as integer) as n from {{ source('raw', 'a') }}",
        "n",
        "not_null",
    );
    assert!(
        found.contains("gets as far as model.m\n") && found.contains("- I see it in flag in raw.a (raw/a.csv), but I can't tell"),
        "{found}"
    );
    let table = |sql: &str| format!("{{{{ config(materialized='table') }}}} {sql} from {{{{ source('raw', 'a') }}}}");
    // The SQL takes care of this one, but not of anything else in there. So it's the other text again.
    let sql = table("select id, cast(nullif(flag, 'bad') as integer) as f, cast(lower(payload) as integer) as n");
    let found = model(&[("a", "id,flag,payload\n1,bad,BAD\n2,2,3\n")], &sql, "n", "not_null");
    assert!(found.contains("- I see it in flag in raw.a (raw/a.csv), but I can't tell"), "{found}");
    // And here it only looks at it because there's another row.
    let sql = table("select id, cast(max(flag) as integer) as n") + " group by id having count(*) > 1";
    let found = model(&[("a", "id,flag\n1,bad\n1,7\n2,3\n")], &sql, "n", "not_null");
    assert!(found.contains("- It comes from flag in raw.a (raw/a.csv), where 1 of the 3 rows has it."), "{found}");
    let rows = &[("a", "id,note,qty\n1,fine,1\n2,bad,2\n3,good,bad\n")];
    // DuckDB says which column it was.
    says(
        &model(rows, &table("select id, note, cast(qty as integer) as qty"), "id", "not_null"),
        "m can't be built
         m < raw.a.qty 1/3
         starts at source.raw.a
         - m can't be built. Conversion Error: CSV Error on Line: 4 Error when converting column \"qty\". Could not convert string \"bad\" to 'INTEGER'
         - It comes from qty in raw.a (raw/a.csv), where 1 of the 3 rows has it.",
    );
    // Here it doesn't. But the model only passes the note on.
    says(
        &model(rows, &table("select id, note, cast(trim(qty) as integer) as qty"), "id", "not_null"),
        "m can't be built
         m < raw.a.qty 1/3
         starts at source.raw.a
         - m can't be built. Conversion Error: Could not convert string 'bad' to INT32
         - It comes from qty in raw.a (raw/a.csv), where 1 of the 3 rows has it.",
    );
    says(
        &model(rows, &table("select id, upper(note) as note, cast(trim(qty) as integer) as qty"), "id", "not_null"),
        "m can't be built
         m
         gets as far as model.m
         - m can't be built. Conversion Error: Could not convert string 'bad' to INT32
         - I can't tell which bad that's about, because it's in note in raw.a (raw/a.csv) and qty in raw.a (raw/a.csv). See models/m.sql.",
    );
    // This one is in the SQL itself.
    says(
        &model(rows, &table("select id, note, cast('bad' as integer) as qty"), "id", "not_null"),
        "m can't be built
         m
         gets as far as model.m
         - m can't be built. Conversion Error: Could not convert string 'bad' to INT32
         - I can't see where bad comes from. See models/m.sql.",
    );
    // A column of the view can have any name. And only what the model takes from it counts.
    for (from, way) in [("*", vec!["m", "stg", "raw.a"]), ("id, cast(trim(raw) as integer) as n", vec!["m"])] {
        let dir =
            one_model(rows, &format!("{{{{ config(materialized='table') }}}} select {from} from {{{{ ref('stg') }}}}"), "id", "not_null");
        write(
            dir.path(),
            "models/stg.sql",
            "select id, 1 as v, qty as raw, cast(trim(qty) as integer) as qty from {{ source('raw', 'a') }}",
        );
        let found = trail(dir.path(), None).unwrap();
        assert_eq!(found.stops.iter().map(|stop| stop.name.as_str()).collect::<Vec<_>>(), way, "{:?}", found.said);
        assert_eq!(found.said[1].starts_with("That goes wrong in stg"), from == "*", "{:?}", found.said);
    }
    // A view that doesn't work, for another reason than what's in a column.
    let dir = shop(&[
        (
            "models/stg_orders.sql",
            "select id as order_id, customer_id, status, case when id = 5 then error('no way') else amount end as amount from {{ source('raw', 'orders') }}",
        ),
        ("models/schema.yml", "models: []\n"),
    ]);
    tells(
        &dir,
        None,
        "orders can't be built
         orders < stg_orders
         starts at model.stg_orders
         - orders can't be built. Invalid Input Error: no way
         - That goes wrong in stg_orders, which only does its work when something reads it.",
    );
    // What a check makes out of the rows isn't in there itself.
    let next = "{% test next(model, column_name) %}select {{ column_name }} + 1 as {{ column_name }} from {{ model }}{% endtest %}";
    let dir = project(&[
        ("seeds/one.csv", "id\n1\n"),
        ("macros/next.sql", next),
        ("seeds/seeds.yml", "seeds:\n  - {name: one, columns: [{name: id, data_tests: [next]}]}\n"),
    ]);
    tells(
        &dir,
        None,
        "next on one.id
         one
         gets as far as seed.one
         - next on one.id found 1 row.",
    );
}

#[test]
fn knows_when_it_is_about_other_rows_by_now() {
    let sql = "{{ config(materialized='table') }} select id, code as code from {{ source('raw', 'a') }}";
    let dir = one_model(&[("a", "id,code\n1,\n2,ok\n3,ok\n")], sql, "code", "not_null");
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    // As many are empty as before, but it's another one.
    write(dir.path(), "raw/a.csv", "id,code\n1,ok\n2,\n3,ok\n");
    is(
        engine.trail(None).unwrap().as_ref(),
        "not_null on m.code
         m.code 1/3
         gets as far as model.m
         - 1 row in m has no code.
         - In what m is made from, that's not so any more. So the data changed since the last run. Run the factory again.",
    );
    drop(engine);

    // The raw data had it once every time, and now it doesn't have it at all.
    let append = "{{ config(materialized='incremental', incremental_strategy='append') }} select id from {{ source('raw', 'a') }}";
    let dir = one_model(&[("a", "id\n7\n")], append, "id", "unique");
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    run(&engine, RunRequest::default());
    write(dir.path(), "raw/a.csv", "id\n8\n9\n");
    run(&engine, RunRequest::default());
    is(
        engine.trail(None).unwrap().as_ref(),
        "unique on m.id
         m.id 2/4
         gets as far as model.m
         - id 7 is in m more than once.
         - The SQL of m doesn't give that now. m keeps the rows of earlier runs, so it can come from one of those.",
    );
}

#[test]
fn copes_with_columns_that_have_nothing_in_common() {
    let dir = warehouse(
        "ALTER TABLE orders ADD COLUMN day DATE DEFAULT '2026-02-03'; ALTER TABLE orders ADD COLUMN tags INTEGER[] DEFAULT [1, 2];
         ALTER TABLE orders ADD COLUMN took INTERVAL DEFAULT INTERVAL 1 HOUR; UPDATE orders SET cust = 777 WHERE id = 70;",
        &[
            CUSTOMERS,
            (
                "models/orders.sql",
                "select id as order_id, coalesce(cust, year(day), len(tags), epoch(took)::int) as customer_no from {{ source('raw', 'orders') }}",
            ),
            (
                "models/schema.yml",
                &checked("orders", "customer_no", "{relationships: {arguments: {to: ref('customers'), field: customer_no}}}"),
            ),
        ],
    );
    tells(
        &dir,
        None,
        "relationships on orders.customer_no
        orders.customer_no 1/5000 < raw.orders.cust 1/5000
        not in customers.customer_no < raw.customers.id
        starts at source.raw.orders
        - 1 row in orders has a customer_no that customers doesn't have: 777.
        - It comes from cust in raw.orders, where 1 of the 5,000 rows has it. That row has placed 2026-01-01 01:10:00.
        - raw.customers has no row for it. So either a row is missing there, or raw.orders is wrong.",
    );
}

/// Nearly every table has an `id`, and nearly every project gives those another name. So two rows with the same number in there have
/// nothing to do with each other.
#[test]
fn knows_whose_id_it_is() {
    let people = "id,name,city\n1,Ann,Oslo\n2,Bob,Paris\n3,Cat,\n4,Dan,Lund\n";
    let sales = "id,person,amount\n1,4,10\n2,4,20\n3,2,30\n4,1,40\n5,3,50\n6,1,60\n";
    for sql in [
        "select s.id as sale_id, p.city from {{ source('raw', 'sales') }} s join {{ source('raw', 'people') }} p on s.person = p.id",
        "with s as (select * from {{ source('raw', 'sales') }}), p as (select * from {{ source('raw', 'people') }})
         select s.id as sale_id, p.city from s left join p on p.id = s.person",
        "with s as (select id as sale_id, person from {{ source('raw', 'sales') }}), p as (select id as person, city from {{ source('raw', 'people') }})
         select sale_id, city from s left join p using (person)",
    ] {
        says(
            &model(&[("sales", sales), ("people", people)], sql, "city", &listed("Oslo, Lund")),
            "accepted_values on m.city
             m.city 1/6 < raw.people.city 1/4
             starts at source.raw.people
             - 1 row in m has a city that isn't in the list: Paris. The list has Oslo, Lund.
             - It comes from city in raw.people (raw/people.csv), where 1 of the 4 rows has it.
             - If it can be right, it belongs in the list in models/schema.yml. If not, raw.people has it wrong.",
        );
        // Only the sale knows which of the people it was.
        says(
            &model(&[("sales", sales), ("people", people)], sql, "city", "not_null"),
            "not_null on m.city
             m.city 1/6 < raw.people.city 1/4
             starts at source.raw.people
             - 1 row in m has no city.
             - city is already empty in raw.people (raw/people.csv), in 1 of the 4 rows.",
        );
        // This one isn't there. Someone else without a city has nothing to do with that.
        says(
            &model(&[("sales", &sales.replace("5,3,50", "5,9,50")), ("people", people)], &sql.replace(" join", " left join").replace("left left", "left"), "city", "not_null"),
            "not_null on m.city
             m.city 1/6 < raw.sales.person 1/6
             not in raw.people.id
             starts at source.raw.sales
             - 1 row in m has no city.
             - m looks up city in raw.people by person = id, and there's no row for 9 there.
             - It comes from person in raw.sales (raw/sales.csv), where 1 of the 6 rows has it.
             - raw.people (raw/people.csv) has no row for it. So either a row is missing there, or raw.sales (raw/sales.csv) is wrong.",
        );
    }
    // Here, nothing says which sale it is either.
    says(
        &model(
            &[("sales", sales), ("people", people)],
            "select s.amount * 2 as double, p.city from {{ source('raw', 'sales') }} s join {{ source('raw', 'people') }} p on s.person = p.id",
            "city",
            "not_null",
        ),
        "not_null on m.city
         m.city 1/6
         gets as far as model.m
         - 1 row in m has no city.
         - Some rows have no city in raw.people (raw/people.csv) either, but I can't tell whether these were made from those. See models/m.sql.",
    );
}

#[test]
fn says_how_many_there_really_are() {
    let many = "INSERT INTO orders SELECT i, 1, NULL, 1, '2026-05-05' FROM range(10000, 260000) t(i);";
    let found = trail(warehouse(many, &[RAW]).path(), None).unwrap();
    assert_eq!(
        found.said,
        ["250,000 rows in raw.orders have no st.".to_string()],
        "It only follows some of them, so it can't say which one is the first"
    );
    let same = "INSERT INTO orders SELECT 60, 1, 'paid', if(i = 100000, 2, 1), '2026-05-05' FROM range(100001) t(i); DELETE FROM orders WHERE id = 60 AND placed < '2026-05-01';";
    let found = trail(warehouse(same, &[RAW]).path(), None).unwrap();
    assert!(found.said[0].starts_with("id 60 is in raw.orders more than once."), "{:?}", found.said);
    assert!(!found.said.iter().any(|line| line.contains("exactly the same")), "{:?}", found.said);
}

/// When there are too many rows to follow all of them, what it says is still about all of them, or it says that it isn't.
#[test]
fn says_when_it_only_followed_some_of_them() {
    let files = [ORDERS_WITH_NAMES, ("models/schema.yml", "models: [{name: orders, columns: [{name: order_id, data_tests: [unique]}]}]\n")];
    // Nearly every order has a customer of its own, and all of those are in there twice. Most others aren't.
    let twice = "INSERT INTO orders SELECT i, i, 'paid', 1, '2026-05-05' FROM range(5000, 65000) t(i);
                 INSERT INTO customers SELECT i, 'x', 'y' FROM range(200, 65000) t(i);
                 INSERT INTO customers SELECT * FROM customers;
                 INSERT INTO customers SELECT i, 'x', 'y' FROM range(200000, 300000) t(i);";
    let found = trail(warehouse(twice, &files).path(), None).unwrap();
    let said = &found.said[0];
    assert!(said.starts_with("65,000 values of order_id are in orders more than once: ") && said.ends_with(" and 64,997 more."), "{said}");
    assert_eq!(found.said[1], "That's a lot, so I only followed 100,000 of those rows.");
    // It looked at all of these. But it didn't see every customer that has one of them: there are 60,200.
    let [first, last] = &found.stops[..] else { panic!("{:?}", found.stops) };
    assert_eq!((first.rows, first.total, first.at_least), (Some(130_000), Some(130_000), false));
    assert!(last.at_least && last.total == Some(230_000) && last.rows.is_some_and(|n| (100_000..120_400).contains(&n)), "{last:?}");
    assert!(found.found && found.said[2].contains(" and at least "), "{:?}", found.said);

    // The customers are in the raw data, and the model leaves them out. That's so for all of them, or for half.
    let customers = ("models/customers.sql", "select id as customer_no, name from {{ source('raw', 'customers') }} where name <> 'old'");
    let check = checked("orders", "customer_no", "{relationships: {arguments: {to: ref('customers'), field: customer_no}}}");
    for (known, expected) in [
        (125_000, "- raw.customers does have those that I followed, but customers leaves them out."),
        (65_000, " of those that I followed, but customers leaves those out. The others aren't there either."),
    ] {
        let lost = format!(
            "INSERT INTO orders SELECT i, i, 'paid', 1, '2026-05-05' FROM range(5000, 125000) t(i);
             INSERT INTO customers SELECT i, 'old', 'x' FROM range(5000, {known}) t(i);"
        );
        let dir = warehouse(&lost, &[ORDERS_WITH_NAMES, customers, ("models/schema.yml", &check)]);
        let found = text(trail(dir.path(), None).as_ref());
        assert!(found.contains("- 120,000 rows in orders have a customer_no that customers doesn't have: "), "{found}");
        assert!(found.contains(expected), "{found}");
    }
    // These are only three, however many rows they come from. So it looked for all of them.
    let lost = "INSERT INTO orders SELECT i, 5000 + i % 3, 'paid', 1, '2026-05-05' FROM range(5000, 125000) t(i);
                INSERT INTO customers SELECT i, 'old', 'x' FROM range(5000, 5003) t(i);";
    let totals = "{{ config(materialized='table') }} select customer_no, count(*) as n from {{ ref('orders') }} group by 1";
    let check = check.replace("name: orders", "name: totals");
    let files = [ORDERS_WITH_NAMES, customers, ("models/totals.sql", totals), ("models/schema.yml", &check)];
    let found = text(trail(warehouse(lost, &files).path(), None).as_ref());
    assert!(found.contains("- raw.customers does have them, but customers leaves them out."), "{found}");

    // Nothing in these rows says which order it is. So it looked at all of the orders.
    let lost = "INSERT INTO orders SELECT i, i % 200, 'paid', 1, '2026-05-05' FROM range(5000, 125000) t(i);
                INSERT INTO orders SELECT i, 99999, 'paid', 1, '2026-05-05' FROM range(200000, 200010) t(i);";
    let names = "select c.name from {{ source('raw', 'orders') }} o left join {{ source('raw', 'customers') }} c on o.cust = c.id";
    let files = [("models/names.sql", names), ("models/schema.yml", &checked("names", "name", "not_null"))];
    let found = trail(warehouse(lost, &files).path(), None).unwrap();
    let last = found.stops.last().unwrap();
    assert_eq!((last.name.as_str(), last.rows, last.total, last.at_least), ("raw.orders", Some(10), Some(125_010), false), "{found:?}");

    // Ten rows go into each one that's empty. With only some of those, it isn't clear for all of them where they come from.
    let empty = "CREATE TABLE more AS SELECT i % 60000 AS nr, NULL::VARCHAR AS code, 1 AS amount FROM range(594000) t(i);
                 INSERT INTO web SELECT nr + 10000, code, amount FROM more;
                 INSERT INTO store SELECT i % 60000 + 10000, NULL, 1 FROM range(594000, 600000) t(i);";
    let files = [
        SALES,
        ("models/totals.sql", "{{ config(materialized='table') }} select sale, min(code) as code from {{ ref('sales') }} group by 1"),
        ("models/schema.yml", "models: [{name: totals, columns: [{name: code, data_tests: [not_null]}]}]\n"),
    ];
    let found = trail(warehouse(empty, &files).path(), None).unwrap();
    assert_eq!((found.cause.as_str(), found.found), ("source.raw.web", true), "{:?}", found.said);
}

/// What it looks things up with isn't something that people have to see.
#[test]
fn finds_a_row_by_what_another_table_knows() {
    let orders: String = (1..=40).map(|i| format!("{i},{},note {i}\n", i % 4)).collect();
    let dir = one_model(
        &[("a", &format!("id,b_id,note\n{orders}")), ("b", "id,name\n1,Ann\n2,Bob\n3,Cat\n")],
        "select a.note, b.name from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on a.b_id = b.id",
        "name",
        "not_null",
    );
    let found = text(trail(dir.path(), None).as_ref());
    assert!(found.contains("not in raw.b.id\nstarts at source.raw.a\n") && found.contains("there's no row for 0 there"), "{found}");
    // It writes the name in another way. So these are its own rows.
    let sql = "select a.note, upper(b.name) as name from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on a.b_id = b.id";
    write(dir.path(), "models/m.sql", sql);
    write(dir.path(), "models/schema.yml", &checked("m", "name", &listed("Ann, BOB, CAT")));
    let found = trail(dir.path(), None).unwrap();
    assert!(found.said[1].starts_with("In raw.b (raw/b.csv), name says Ann, and that would be fine."), "{:?}", found.said);
    let columns: Vec<String> = found.rows.unwrap().columns.into_iter().map(|column| column.name).collect();
    assert_eq!((found.place.as_str(), columns), ("m", vec!["note".to_string(), "name".to_string()]));

    // The same for the rows that some others are made from.
    let orders: String = (1..=40).map(|i| format!("{i},{i},note {i},{}\n", i % 4 - 1)).collect();
    let codes: String = (1..=40).map(|i| format!("{i},x{i}\n")).collect();
    let dir = one_model(
        &[("a", &format!("id,b_id,note,amount\n{orders}")), ("b", &format!("id,code\n{codes}"))],
        "select code, amount from {{ ref('mid') }}",
        "code",
        "not_null",
    );
    let sql = "select a.note, a.amount, 'c-' || b.code as code from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on a.b_id = b.id";
    write(dir.path(), "models/mid.sql", sql);
    write(dir.path(), "tests/low.sql", "select * from {{ ref('m') }} where amount < 0");
    let found = trail(dir.path(), None).unwrap();
    assert_eq!(found.said, ["low on m found 10 rows.", "They're made from 10 rows in mid."]);
    let columns: Vec<String> = found.rows.unwrap().columns.into_iter().map(|column| column.name).collect();
    assert_eq!((found.place.as_str(), columns), ("mid", vec!["note".to_string(), "amount".to_string(), "code".to_string()]));
}

#[test]
fn looks_at_raw_data_itself() {
    let dir = warehouse("INSERT INTO orders VALUES (6000, 1, 'lost', 1, '2026-05-05');", &[RAW]);
    tells(
        &dir,
        None,
        "accepted_values on raw.orders.st
        raw.orders.st 1/5001
        starts at source.raw.orders
        - 1 row in raw.orders has a st that isn't in the list: lost. The list has paid, open.
        - That row has placed 2026-05-05 00:00:00.
        - If it can be right, it belongs in the list in models/sources.yml. If not, raw.orders has it wrong.",
    );
    let dir = warehouse("INSERT INTO orders VALUES (6000, 1, NULL, 1, '2026-05-05');", &[RAW]);
    tells(
        &dir,
        None,
        "not_null on raw.orders.st
        raw.orders.st 1/5001
        starts at source.raw.orders
        - 1 row in raw.orders has no st.
        - That row has placed 2026-05-05 00:00:00.",
    );
    let dir = warehouse("INSERT INTO orders VALUES (60, 1, 'paid', 1, '2026-05-05');", &[RAW]);
    tells(
        &dir,
        None,
        "unique on raw.orders.id
        raw.orders.id 2/5001
        starts at source.raw.orders
        - id 60 is in raw.orders more than once.
        - Those rows aren't the same: they have another cust, st, amount, placed.",
    );
}

#[test]
fn skips_what_has_no_table_and_finds_out_what_an_append_does() {
    let dir = shop(&[
        ("raw/orders.csv", &(ORDERS.to_string() + "9,99,paid,90,2026-01-09 08:00:00\n")),
        (
            "models/stg_orders.sql",
            "{{ config(materialized='ephemeral') }} select id as order_id, customer_id, status, amount from {{ source('raw', 'orders') }}",
        ),
        (
            "models/orders.sql",
            "{{ config(materialized='table') }} select customer_id, sum(amount) as amount from {{ ref('stg_orders') }} group by 1",
        ),
        ("models/revenue.sql", "select 1 as one"),
        (
            "models/schema.yml",
            &checked("orders", "customer_id", "{relationships: {arguments: {to: ref('stg_customers'), field: customer_id}}}"),
        ),
    ]);
    let found = trail(dir.path(), None).unwrap();
    assert_eq!(found.stops.iter().map(|stop| stop.name.as_str()).collect::<Vec<_>>(), ["orders", "raw.orders"]);
    assert_eq!(found.cause, "source.raw.orders");

    // Nothing says which orders it has already.
    let append =
        "{{ config(materialized='incremental', incremental_strategy='append') }} select order_id, status from {{ ref('stg_orders') }}";
    let dir = shop(&[("models/history.sql", append), ("models/schema.yml", &checked("history", "order_id", "unique"))]);
    tells(&dir, None, "nothing");
    tells(
        &dir,
        None,
        "unique on history.order_id
         history.order_id 16/16
         starts at model.history
         - 8 values of order_id are in history more than once: 1, 2, 3 and 5 more.
         - The SQL of history gives them only once. But history keeps the rows of earlier runs and has no unique_key, so a later run adds the same rows again. See models/history.sql.",
    );

    // This one only takes what's new. But once, the raw data had something twice.
    let newer = "{{ config(materialized='incremental', incremental_strategy='append') }} select id from {{ source('raw', 'a') }}
                 {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}";
    let dir = one_model(&[("a", "id\n7\n7\n")], newer, "id", "unique");
    trail(dir.path(), None).unwrap();
    write(dir.path(), "raw/a.csv", "id\n7\n");
    tells(
        &dir,
        None,
        "unique on m.id
         m.id 2/2
         gets as far as model.m
         - id 7 is in m more than once.
         - The SQL of m doesn't give that now. m keeps the rows of earlier runs, so it can come from one of those.",
    );
}

#[test]
fn says_so_when_the_data_changed_since_the_run() {
    let bad = ORDERS.to_string() + "9,3,lost,90,2026-01-09 08:00:00\n";
    let check = "accepted_values on stg_orders.status";
    // A view shows what's in the file now.
    let dir = shop(&[("raw/orders.csv", &bad)]);
    trail(dir.path(), None).unwrap();
    write(dir.path(), "raw/orders.csv", ORDERS);
    let engine = Engine::open(dir.path()).unwrap();
    let expected = format!(
        "{check}
         stg_orders
         gets as far as model.stg_orders
         - {check} doesn't find anything any more, so the data changed since the last run. Run the factory again."
    );
    is(engine.trail(None).unwrap().as_ref(), &expected);
    drop(engine);

    // A table still has it.
    let table = "{{ config(materialized='table') }} select id as order_id, customer_id, status, amount, ordered_at from {{ source('raw', 'orders') }}";
    let dir = shop(&[("raw/orders.csv", &bad), ("models/stg_orders.sql", table)]);
    trail(dir.path(), None).unwrap();
    write(dir.path(), "raw/orders.csv", ORDERS);
    let expected = format!(
        "{check}
         stg_orders.status 1/9
         gets as far as model.stg_orders
         - 1 row in stg_orders has a status that isn't in the list: lost. The list has paid, open.
         - In what stg_orders is made from, that's not so any more. So the data changed since the last run. Run the factory again."
    );
    is(Engine::open(dir.path()).unwrap().trail(None).unwrap().as_ref(), &expected);

    let dir = shop(&[]);
    fs::remove_file(dir.path().join("raw/customers.csv")).unwrap();
    let found = trail(dir.path(), None).unwrap();
    assert_eq!((found.what.as_str(), found.files), ("raw.customers can't be built", vec!["raw/customers.csv".to_string()]));
}

#[test]
fn is_about_what_was_built_and_not_about_what_someone_is_writing() {
    let dir = shop(&[("raw/orders.csv", &(ORDERS.to_string() + "9,3,lost,90,2026-01-09 08:00:00\n"))]);
    let engine = Engine::open(dir.path()).unwrap();
    let nothing = engine.trail(None).unwrap_err().to_string();
    assert_eq!(nothing, "There's no run to look at yet. Run the factory first.");
    run(&engine, RunRequest::default());
    let before = engine.trail(None).unwrap().unwrap();
    assert!(!before.edited);

    write(dir.path(), "models/stg_orders.sql", "select nonsense from nowhere");
    write(dir.path(), "models/schema.yml", "models: []\n");
    engine.reload().unwrap();
    let after = engine.trail(None).unwrap().unwrap();
    assert_eq!((after.edited, text(Some(&after))), (true, text(Some(&before))));
    assert!(after.task(None).contains("Some files changed since that was found out"), "{}", after.task(None));

    // And a try has a trail of its own.
    let id = "accepted_values on orders.status";
    write(
        dir.path(),
        "models/stg_orders.sql",
        "select id as order_id, customer_id, status, amount, ordered_at from {{ source('raw', 'orders') }}",
    );
    write(dir.path(), "models/schema.yml", &checked("orders", "status", "{accepted_values: {arguments: {values: [paid, open]}}}"));
    let engine = Arc::new(engine);
    engine.reload().unwrap();
    let rig = Rig::beside(&engine);
    rig.work(rig.start().unwrap(), &Wish::default()).unwrap();
    let there = rig.attempt().unwrap().engine.clone();
    let found = there.trail(Some("model.orders")).unwrap().unwrap();
    assert_eq!((found.what.as_str(), found.cause.as_str(), found.edited), (id, "source.raw.orders", false));
}

#[test]
fn says_what_else_is_wrong_and_what_waits() {
    let checks = "models:
  - name: stg_orders
    columns:
      - {name: status, data_tests: [{accepted_values: {arguments: {values: [paid, open]}, config: {severity: warn}}}]}
      - {name: order_id, data_tests: [unique]}
      - {name: customer_id, data_tests: [{relationships: {arguments: {to: ref('stg_customers'), field: customer_id}}}]}
";
    let dir = shop(&[("raw/orders.csv", &(ORDERS.to_string() + "8,99,lost,90,2026-01-09 08:00:00\n")), ("models/schema.yml", checks)]);
    let found = trail(dir.path(), None).unwrap();
    // What only warns comes last, although it's the first one in the file.
    assert_eq!(found.what, "unique on stg_orders.order_id");
    let others: Vec<&str> = found.others.iter().map(|other| other.what.as_str()).collect();
    assert_eq!(others, ["relationships on stg_orders.customer_id", "accepted_values on stg_orders.status"]);
    assert_eq!(found.holds, ["orders", "revenue"]);
    assert_eq!(
        (found.files, found.raw),
        (["models/stg_orders.sql", "raw/orders.csv", "models/schema.yml"].map(String::from).to_vec(), vec!["raw/orders.csv".into()])
    );
    let rows = found.rows.unwrap();
    assert_eq!((found.place.as_str(), rows.rows.len(), rows.rows[1][2].as_deref()), ("raw.orders", 2, Some("lost")));

    let engine = Engine::open(dir.path()).unwrap();
    let what = |id: &str| engine.trail(Some(id)).unwrap().map(|trail| trail.what);
    assert_eq!(what(&found.others[1].id).unwrap(), "accepted_values on stg_orders.status");
    // Nothing waits for what only warns.
    assert_eq!(engine.trail(Some(&found.others[1].id)).unwrap().unwrap().holds, [""; 0]);
    // It waits for that, and nothing is wrong with the customers.
    assert_eq!(what("model.revenue").unwrap(), "unique on stg_orders.order_id");
    assert_eq!(what("model.stg_customers"), None);
    assert_eq!(engine.trail(Some("model.nothing")).unwrap_err().to_string(), "There is no 'model.nothing' in shop");
    assert_eq!(what("unique on stg_orders.order_id"), what("unique_stg_orders_order_id"));
}

#[test]
fn odd_names_and_values_do_no_harm() {
    // That's also what dbt calls the values that it found, and it only gives each of them once.
    let found = model(
        &[("a", &format!("code\n{}ok\n", "x\n".repeat(100)))],
        "select code as value_field from {{ source('raw', 'a') }}",
        "value_field",
        &listed("ok"),
    );
    assert!(found.contains("- 100 rows in m have a value_field that isn't in the list: x."), "{found}");
    let odd =
        "id,\"Customer No.\",\"st\"\"atus\"\n1,1,ok\n2,2,\"no\nway\"\n3,3,\" \"\n4,3,\"\u{1b}[31mred\u{202e}\u{e0041}\"\n5,3,ok\n6,3,ok\n";
    let nothing = "select 1 as one";
    let files = [
        ("raw/orders.csv", odd),
        ("models/stg_orders.sql", nothing),
        ("models/orders.sql", nothing),
        ("models/revenue.sql", nothing),
        ("models/odd.sql", "select id, \"Customer No.\", \"st\"\"atus\" from {{ source('raw', 'orders') }}"),
        (
            "models/schema.yml",
            "models:\n  - name: odd\n    columns:\n      - {name: '\"st\"\"atus\"', data_tests: [{accepted_values: {arguments: {values: [ok]}}}]}\n",
        ),
    ];
    let found = trail(shop(&files).path(), None).unwrap();
    assert_eq!(
        found.said[0],
        "3 rows in odd have a st\"atus that isn't in the list: \u{fffd}[31mred\u{fffd}\u{fffd}, \" \", no\u{fffd}way. The list has ok."
    );
    assert_eq!((found.cause.as_str(), found.stops.len()), ("source.raw.orders", 2));
    let task = found.task(None);
    let hidden = |c: char| c.is_control() && c != '\n' || matches!(c, '\u{202e}' | '\u{e0041}');
    assert!(!task.chars().any(hidden), "{task:?}");

    // Without quotes, capitals make no difference.
    let mut files = files;
    files[0].1 = "id,status\n1,ok\n2,lost\n";
    files[4].1 = "select ID, STATUS as Status from {{ source('raw', 'orders') }}";
    let schema = checked("odd", "STATUS", "{accepted_values: {arguments: {values: [ok]}}}");
    files[5].1 = &schema;
    let found = trail(shop(&files).path(), None).unwrap();
    assert_eq!(found.stops.iter().map(|stop| stop.column.as_deref().unwrap()).collect::<Vec<_>>(), ["Status", "status"]);
}

#[test]
fn finds_the_mistake_in_the_example() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("harbour-bikes");
    gremlin::example::unpack(&root).unwrap();
    let found = trail(&root, None).unwrap();
    is(
        Some(&found),
        "relationships on station_visits.station_id
         station_visits.station_id 51/10496 < stg_trips.end_station_id 51/5248 < operations.trips.end_station_id 51/5248
         not in stations.station_id
         starts at source.operations.trips
         - 51 rows in station_visits have a station_id that stations doesn't have: ST-25.
         - It comes from end_station_id in operations.trips (raw/trips.csv), where 51 of the 5,248 rows have it. The first one has started_at 2026-10-18 15:36:29.
         - seeds/stations.csv has no row for it. So either a row is missing there, or operations.trips (raw/trips.csv) is wrong.",
    );
    assert_eq!(found.holds, ["station_balance", "Morning van route"]);
    let task = found.task(None);
    for part in ["ST-25", "seeds/stations.csv", "Leave the raw data alone (raw/trips.csv)", "gremlin try", "stop and ask me"] {
        assert!(task.contains(part), "{part} isn't in there:\n{task}");
    }
    // Rows can have something private in them.
    assert!(!task.contains("T04234"), "{task}");
}

#[test]
fn is_only_sure_about_nearly_all_of_the_rows() {
    let rows = |from: usize, to: usize, code: &str| (from..=to).map(|i| format!("{i},{code}\n")).collect::<String>();
    // Every machine makes up a few of them.
    let made_up = |over: usize, from: &str| {
        format!("select id, case when id > {over} and id <= 100 then concat('', 'X') else code end as code from {from}")
    };
    for (raw, stg, end) in [(81, 90, "gets as far as"), (90, 100, "starts at"), (95, 98, "starts at")] {
        let a = "id,code\n".to_string() + &rows(1, raw, "X") + &rows(raw + 1, 120, "ok");
        let dir = one_model(&[("a", &a)], &made_up(stg, "{{ ref('stg') }}"), "code", &listed("ok"));
        write(dir.path(), "models/stg.sql", &made_up(raw, "{{ source('raw', 'a') }}"));
        let found = text(trail(dir.path(), None).as_ref());
        assert!(found.contains(&format!("{end} source.raw.a\n")), "{raw}\n{found}");
    }
    // Half of them come from somewhere else.
    let both = "select id, code from {{ source('raw', 'a') }} union all select id, code from {{ source('raw', 'b') }}";
    let (a, b) = ("id,code\n".to_string() + &rows(1, 5, "X"), "id,code\n".to_string() + &rows(6, 9, "X") + "10,ok\n");
    says(
        &model(&[("a", &a), ("b", &b)], both, "code", &listed("ok")),
        "accepted_values on m.code
         m.code 9/10 < raw.a.code 5/5
         gets as far as source.raw.a
         - 9 rows in m have a code that isn't in the list: X. The list has ok.
         - It comes from code in raw.a (raw/a.csv), where 5 of the 5 rows have it.
         - In 4 of the rows, it comes from code in raw.b (raw/b.csv).
         - If it can be right, it belongs in the list in models/schema.yml. If not, raw.a has it wrong.",
    );
    // Nearly all of the rows come from the first one, but only one of the two values.
    let (a, b) = ("id,code\n".to_string() + &rows(1, 99, "X"), "id,code\n100,Y\n101,ok\n");
    let found = model(&[("a", &a), ("b", b)], both, "code", &listed("ok"));
    assert!(found.contains("m.code 100/101 < raw.a.code 99/99\ngets as far as source.raw.a\n"), "{found}");
    // When both are in the same table, it does start there.
    says(
        &model(
            &[("a", "id,code,other\n1,X,\n2,,X\n3,X,ok\n4,,X\n5,ok,ok\n")],
            "select id, coalesce(code, other) as code from {{ source('raw', 'a') }}",
            "code",
            &listed("ok"),
        ),
        "accepted_values on m.code
         m.code 4/5 < raw.a.code 2/5
         starts at source.raw.a
         - 4 rows in m have a code that isn't in the list: X. The list has ok.
         - It comes from code in raw.a (raw/a.csv), where 2 of the 5 rows have it.
         - In 2 of the rows, it comes from other in raw.a (raw/a.csv).
         - If it can be right, it belongs in the list in models/schema.yml. If not, raw.a has it wrong.",
    );
    // A great many rows, and the first ones all come from the same place.
    let many = "INSERT INTO web SELECT i, 'lost', 1 FROM range(10000, 120000) t(i);
                INSERT INTO store SELECT i, 'lost', 1 FROM range(200000, 520000) t(i);";
    let check = "models: [{name: sales, columns: [{name: code, data_tests: [known]}]}]\n";
    let known = "{% test known(model, column_name) %}select * from {{ model }} where {{ column_name }} = 'lost'{% endtest %}";
    let found = trail(warehouse(many, &[SALES, ("models/schema.yml", check), ("macros/known.sql", known)]).path(), None).unwrap();
    assert_eq!((found.cause.as_str(), found.found), ("source.raw.store", false), "{:?}", found.said);

    // One value is in nearly all of the rows, and that's the one that has nothing to do with it.
    let ids: String = (1..=9).flat_map(|i| [i, i]).chain(10..40).map(|i| format!("{i}\n")).collect();
    let sql = "select id from {{ source('raw', 'a') }} union all select 10 from range(500)";
    let found = model(&[("a", &format!("id\n{ids}"))], sql, "id", "unique");
    assert!(found.contains("gets as far as model.m\n") && found.contains("- m makes id itself"), "{found}");
    let ids = "id\n".to_string() + &(1..=10).map(|i| format!("{i}\n")).collect::<String>();
    says(
        &model(
            &[("a", &ids), ("b", &ids)],
            "select id from (select id from {{ source('raw', 'a') }} union all select id from {{ source('raw', 'b') }}) u,
                 lateral (select unnest(range(case when u.id = 10 then 500 else 1 end)))",
            "id",
            "unique",
        ),
        "unique on m.id
         m.id 1018/1018
         starts at model.m
         - 10 values of id are in m more than once: 10, 1, 2 and 7 more.
         - raw.a (raw/a.csv) has them only once, but m gives several rows the same id. See models/m.sql.",
    );
    let codes = "code\n".to_string() + &(1..=9).map(|i| format!("A{i}\n")).collect::<String>() + &"ZZ\n".repeat(91);
    let fine: Vec<String> = (1..=9).map(|i| format!("A{i}")).collect();
    let found = model(&[("a", &codes)], "select lower(code) as code from {{ source('raw', 'a') }}", "code", &listed(&fine.join(", ")));
    // Most rows are wrong already, and most values are fine there. So it's a bit of both.
    assert!(found.contains("gets as far as model.m\n") && !found.contains("that would be fine"), "{found}");
    // The customers that are left out hardly count. The one that nearly everyone has was never there.
    let orders = "id,customer\n".to_string() + &(1..=9).map(|i| format!("{i},{i}\n")).collect::<String>() + &rows(10, 100, "99");
    let customers = "id,name\n".to_string() + &(1..=20).map(|i| format!("{i},name {i}\n")).collect::<String>();
    let dir = one_model(
        &[("a", &orders), ("b", &customers)],
        "select id, customer from {{ source('raw', 'a') }}",
        "customer",
        "{relationships: {arguments: {to: ref('b'), field: id}}}",
    );
    write(dir.path(), "models/b.sql", "select id, name from {{ source('raw', 'b') }} where id > 9");
    let found = trail(dir.path(), None).unwrap();
    assert_eq!(found.cause, "source.raw.a", "{:?}", found.said);
    assert!(found.said[2].starts_with("raw.b (raw/b.csv) does have 9 of them, but b leaves those out."), "{:?}", found.said);
}

#[test]
fn checks_whether_a_join_is_why() {
    // Only one version counts, so it's not because there are two of those.
    let versions = ("d", "a_id,active,name\n1,true,x\n1,false,y\n2,true,z\n3,true,w\n");
    let sql =
        "select a.id, d.name, p.amount from {{ source('raw', 'a') }} a left join {{ source('raw', 'd') }} d on d.a_id = a.id and d.active
               left join {{ source('raw', 'pays') }} p on p.a_id = a.id";
    says(
        &model(&[("a", "id\n1\n2\n3\n"), versions, ("pays", "a_id,amount\n1,10\n1,20\n2,30\n3,40\n")], sql, "id", "unique"),
        "unique on m.id
         m.id 2/4 < raw.pays.a_id 2/4
         starts at source.raw.pays
         - id 1 is in m more than once.
         - m puts raw.a together with raw.pays by id = a_id, and that has more than one row for 1.
         - It's already in raw.pays (raw/pays.csv) more than once. Those rows aren't the same: they have another amount.",
    );
    // Here, the model itself is why.
    says(
        &model(
            &[("a", "id\n1\n2\n3\n"), versions],
            "select a.id, d.name from {{ source('raw', 'a') }} a left join {{ source('raw', 'd') }} d on d.a_id = a.id and d.active,
                 lateral (select unnest(range(case when a.id = 1 then 2 else 1 end)))",
            "id",
            "unique",
        ),
        "unique on m.id
         m.id 2/4
         gets as far as model.m
         - id 1 is in m more than once.
         - m puts raw.a together with raw.d by id = a_id, and that has more than one row for 1. But I can't tell whether that's why. See models/m.sql.",
    );
    // Someone loaded everything twice. A model doesn't have to know what to do with that.
    says(
        &model(&[("a", "id,n\n1,5\n2,6\n3,7\n1,5\n2,6\n3,7\n")], "select id, n from {{ source('raw', 'a') }}", "id", "unique"),
        "unique on m.id
         m.id 6/6 < raw.a.id 6/6
         starts at source.raw.a
         - 3 values of id are in m more than once: 1, 2, 3.
         - They're already in raw.a (raw/a.csv) more than once. Those rows are exactly the same.",
    );
    // As many double ones as in the raw data, but those have nothing to do with each other.
    let sql = "select case when x = 'A' then row_number() over () else 99 end as k from {{ source('raw', 'a') }}";
    let found = model(&[("a", "x\nA\nA\nB\nC\n")], sql, "k", "unique");
    assert!(found.contains("starts at model.m\n") && found.contains("- m makes k itself"), "{found}");
    // dbt has a column with this name of its own in what a check finds.
    let found =
        model(&[("a", "id,n\n1,42\n2,42\n3,2\n")], "select id, n as n_records from {{ source('raw', 'a') }}", "n_records", "unique");
    assert!(found.contains("- n_records 42 is in m more than once."), "{found}");
}

#[test]
fn checks_whether_a_missing_row_is_why() {
    let people = "id,name\n1,Ann\n2,Bob\n";
    // Nearly none of these orders say who they are for, and one says it wrong.
    let nobody = "id,customer\n".to_string() + &(1..=9).map(|i| format!("{i},\n")).collect::<String>() + "10,99\n11,1\n12,2\n";
    let sql = "select b.name from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on a.customer = b.id";
    says(
        &model(&[("a", &nobody), ("b", people)], sql, "name", "not_null"),
        "not_null on m.name
         m.name 10/12 < raw.a.customer 9/12
         starts at source.raw.a
         - 10 rows in m have no name.
         - m looks up name in raw.b by customer = id, and for these rows there's no customer to look with.
         - customer is already empty in raw.a (raw/a.csv), in 9 of the 12 rows.",
    );
    let half = nobody.replace("6,\n7,\n8,\n9,\n", "6,99\n7,99\n8,99\n9,99\n");
    let found = model(&[("a", &half), ("b", people)], sql, "name", "not_null");
    assert!(found.contains("- But I can't tell whether that's why name is empty here."), "{found}");
    // The number only says for one of them which order it is.
    let some = "nr,customer\n".to_string() + &",99\n".repeat(9) + "5,\n6,1\n7,2\n";
    says(
        &model(&[("a", &some), ("b", people)], &sql.replace("select", "select a.nr,"), "name", "not_null"),
        "not_null on m.name
         m.name 10/12 < raw.a.customer 9/12
         not in raw.b.id
         starts at source.raw.a
         - 10 rows in m have no name.
         - m looks up name in raw.b by customer = id, and there's no row for 99 there.
         - It comes from customer in raw.a (raw/a.csv), where 9 of the 12 rows have it.
         - raw.b (raw/b.csv) has no row for it. So either a row is missing there, or raw.a (raw/a.csv) is wrong.",
    );
    // The number in the text is there. The model takes out that name itself.
    let dir = warehouse(
        "ALTER TABLE orders ALTER cust TYPE VARCHAR USING printf('%03d', cust);",
        &[
            (
                "models/orders.sql",
                "select o.id as order_id, nullif(c.name, 'name 7') as customer_name from {{ source('raw', 'orders') }} o
                 left join {{ source('raw', 'customers') }} c on o.cust::int = c.id",
            ),
            ("models/schema.yml", &checked("orders", "customer_name", "not_null")),
        ],
    );
    tells(
        &dir,
        None,
        "not_null on orders.customer_name
         orders.customer_name 25/5000
         starts at model.orders
         - 25 rows in orders have no customer_name.
         - orders makes customer_name itself, out of name, and leaves it empty for these rows. See models/orders.sql.",
    );
    // With two columns to look with, one of the tables has it wrong. This one is made by a model that leaves someone out.
    let pairs = [("a", "id,shop,customer\n1,1,1\n2,1,2\n3,2,1\n"), ("raw_b", "shop,id,name\n1,1,Ann\n1,2,Bob\n2,1,Cat\n")];
    let both = "select a.id, b.name from {{ source('raw', 'a') }} a left join {{ ref('b') }} b on a.shop = b.shop and a.customer = b.id";
    for (b, end) in [("where name <> 'Bob'", "gets as far as"), ("", "nothing")] {
        let dir = one_model(&pairs, both, "name", "not_null");
        write(dir.path(), "models/b.sql", &format!("select * from {{{{ source('raw', 'raw_b') }}}} {b}"));
        let found = text(trail(dir.path(), None).as_ref());
        assert!(found.contains(end) && !found.contains("starts at"), "{b}\n{found}");
    }
    // The shop is only half of what says who it is. This is about someone else in the same shop.
    let found = model(
        &[("a", "id,shop,customer\n1,1,1\n2,2,2\n3,3,3\n"), ("b", "shop,code,name\n1,c9,\n2,c2,Bob\n3,c3,Cat\n")],
        "select a.id, b.name from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on a.shop = b.shop and 'c' || a.customer = b.code",
        "name",
        "not_null",
    );
    assert!(!found.contains("starts at") && !found.contains("already empty"), "{found}");
    // There are two rows with this number, and the model doesn't take the empty one.
    let twice = "id,code\n5,\n5,bad\n".to_string() + &(6..=30).map(|i| format!("{i},ok\n")).collect::<String>();
    let sql = "select id as nr, nullif(code, 'bad') as code from {{ source('raw', 'a') }} where code is not null";
    let found = model(&[("a", &twice)], sql, "code", "not_null");
    assert!(found.contains("starts at model.m\n") && found.contains("- m makes code itself, and leaves it empty"), "{found}");
}

#[test]
fn runs_the_sql_again_for_the_same_rows() {
    let table = "{{ config(materialized='table') }}";
    // As many are empty as before, but in another group.
    let sql = format!("{table} select grp, nullif(code, 'bad') as code from {{{{ source('raw', 'a') }}}}");
    let before = "grp,code\nx,bad\nx,bad\ny,ok\ny,ok\nz,ok\nz,ok\n";
    let changed = "In what m is made from, that's not so any more. So the data changed since the last run. Run the factory again.";
    let dir = one_model(&[("a", before)], &sql, "code", "not_null");
    assert!(trail(dir.path(), None).unwrap().said[1].starts_with("m makes code itself"));
    write(dir.path(), "raw/a.csv", &before.replace("y,ok", "y,bad").replace("x,bad", "x,ok"));
    assert_eq!(Engine::open(dir.path()).unwrap().trail(None).unwrap().unwrap().said[1], changed);
    // Nine of the ten values are still wrong, but that's only about nine of a hundred rows.
    let numbers =
        |rest: i64| "id,n\n".to_string() + &(1..=100).map(|i| format!("{i},{}\n", if i < 10 { -i } else { rest })).collect::<String>();
    let sql = format!("{table} select id, case when n < 0 then 'bad' || n else 'ok' end as code from {{{{ source('raw', 'a') }}}}");
    let dir = one_model(&[("a", &numbers(-10))], &sql, "code", &listed("ok"));
    let said = trail(dir.path(), None).unwrap().said;
    assert!(said[1].starts_with("m makes them itself, out of n."), "{said:?}");
    write(dir.path(), "raw/a.csv", &numbers(5));
    let partly = changed.replace("not so any more", "only so for some of them now");
    assert_eq!(Engine::open(dir.path()).unwrap().trail(None).unwrap().unwrap().said[1], partly);
    // Only one row is fine now, but that's half of the values. And one of ten values is gone, but that's not all that's gone.
    let one = "case when n < 0 then 'X' when n = 0 then 'Y' else 'ok' end as code from {{ source('raw', 'a') }}";
    let lines = |ns: &mut dyn Iterator<Item = i64>| ns.enumerate().map(|(i, n)| format!("{i},{n}\n")).collect::<String>();
    let ten = "case when n < 0 then 'bad' || n else 'ok' end as code from {{ source('raw', 'a') }}";
    for (sql, before, after) in [
        (
            format!("{table} select id, {one}"),
            lines(&mut (0..100).map(|i| -i.min(1))),
            lines(&mut (0..100).map(|i| if i == 0 { 5 } else { -1 })),
        ),
        (format!("{table} select {ten}"), lines(&mut (0..100).map(|i| -1 - i % 10)), lines(&mut (0..81).map(|i| -1 - i % 9))),
    ] {
        let dir = one_model(&[("a", &format!("id,n\n{before}"))], &sql, "code", &listed("ok"));
        let said = trail(dir.path(), None).unwrap().said;
        assert!(said[1].starts_with("m makes them itself, out of n."), "{sql}\n{said:?}");
        write(dir.path(), "raw/a.csv", &format!("id,n\n{after}"));
        assert_eq!(Engine::open(dir.path()).unwrap().trail(None).unwrap().unwrap().said[1], partly, "{sql}");
    }
    // Every run gives the rows another number. The rest still says which ones they are.
    let sql = format!("{table} select uuid() as key, n, nullif(code, 'bad') as code from {{{{ source('raw', 'a') }}}}");
    let found = model(&[("a", "n,code\n1,bad\n1,ok\n2,ok\n2,ok\n")], &sql, "code", "not_null");
    assert!(found.contains("starts at model.m\n") && found.contains("- m makes code itself"), "{found}");

    // Someone added the customer after the run. So the model doesn't leave them out.
    let dir = one_model(
        &[("a", "id,customer\n1,1\n2,42\n"), ("b", "id,name\n1,Ann\n")],
        "select id, customer from {{ source('raw', 'a') }}",
        "customer",
        "{relationships: {arguments: {to: ref('b'), field: id}}}",
    );
    write(dir.path(), "models/b.sql", &format!("{table} select id, name from {{{{ source('raw', 'b') }}}}"));
    trail(dir.path(), None).unwrap();
    write(dir.path(), "raw/b.csv", "id,name\n1,Ann\n42,Zed\n");
    is(
        Engine::open(dir.path()).unwrap().trail(None).unwrap().as_ref(),
        "relationships on m.customer
         m.customer 1/2 < raw.a.customer 1/2
         not in b.id < raw.b.id
         gets as far as model.b
         - 1 row in m has a customer that b doesn't have: 42.
         - It comes from customer in raw.a (raw/a.csv), where 1 of the 2 rows has it.
         - raw.b (raw/b.csv) does have it, and b gets it when it's built again. So the data changed since the last run. Run the factory again.",
    );
}

#[test]
fn is_only_about_the_rows_that_the_check_looks_at() {
    let check = "{relationships: {arguments: {to: \"source('raw', 'b')\", field: id}, config: {where: id > 3}}}";
    let rows = &[("a", "id,customer\n1,99\n2,99\n3,99\n4,99\n5,1\n"), ("b", "id,name\n1,Ann\n")];
    let found = model(rows, "select id, customer from {{ source('raw', 'a') }}", "customer", check);
    assert!(found.contains("- 1 row in m has a customer that raw.b doesn't have: 99."), "{found}");
    // The one that's written like this already is left out. So it's made from the other one, in small letters.
    let sql = "select upper(code) as code from {{ source('raw', 'a') }} where code = lower(code)";
    let found = model(&[("a", "code\nx\nX\nok\n")], sql, "code", &listed("OK"));
    assert!(found.contains("There, they're written as X, x."), "{found}");
    // The SQL has this text in it as well.
    let found = model(
        &[("a", "code\nX\nx\nok\n")],
        "select coalesce(nullif(code, 'x'), 'X') as code from {{ source('raw', 'a') }}",
        "code",
        &listed("ok"),
    );
    assert!(found.contains("- I see the same in code in raw.a (raw/a.csv), but I can't tell whether it comes from there."), "{found}");
    // The lowest number of all still has a row to show.
    let sums = "id,region,amount\n1,east,10\n2,east,-9223372036854775808\n3,west,5\n";
    let sql = "{{ config(materialized='table') }} select region, sum(amount) as amount from {{ source('raw', 'a') }} group by 1";
    let found = trail(one_model(&[("a", sums)], sql, "amount", "positive").path(), None).unwrap();
    assert_eq!(found.rows.map(|rows| rows.rows.len()), Some(2), "{:?}", found.said);
}

#[test]
fn never_says_more_than_the_values_show() {
    // Less than half of them come from somewhere else, but that's still a lot.
    let names = ["a", "b", "c", "d", "e"];
    let raw =
        [0, 10, 20, 30, 40].map(|n| format!("id,code\n{}{},ok\n", (1..=9).map(|i| format!("{},X\n", n + i)).collect::<String>(), n + 10));
    let rest = "id\n".to_string() + &(101..=155).map(|i| format!("{i}\n")).collect::<String>();
    let tables: Vec<(&str, &str)> = names.into_iter().zip(raw.iter().map(String::as_str)).chain([("rest", rest.as_str())]).collect();
    let from = names.map(|name| format!("select id, code from {{{{ source('raw', '{name}') }}}}")).join(" union all ");
    let found = model(&tables, &format!("{from} union all select id, 'X' from {{{{ source('raw', 'rest') }}}}"), "code", &listed("ok"));
    assert!(found.contains("gets as far as model.m\n") && found.contains("- In 9 of the 100 rows, it comes from code in raw."), "{found}");

    // One of these is nearly always empty, and then the model takes the other one.
    let people = "id,name\n1,Ann\n2,Bob\n";
    let sql = "select a.id, b.name from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on coalesce(a.x, a.y) = b.id";
    says(
        &model(&[("a", "id,x,y\n11,,99\n12,,1\n13,2,1\n"), ("b", people)], sql, "name", "not_null"),
        "not_null on m.name
         m.name 1/3
         gets as far as model.m
         - 1 row in m has no name.
         - I can't see where that comes from in what m is made from. See models/m.sql.",
    );
    // Every moment is on one of those days. And as a number, it doesn't matter how it's written.
    let moments = "id,at,nr\n1,2026-01-01 08:00:00,x01\n2,2026-01-02 09:00:00,x2\n3,2026-01-02 10:00:00,x3\n";
    let days = "day,at,nr,name\n2026-01-01,2026-01-01 00:30:00,x1,bad\n2026-01-02,2026-01-02 00:30:00,x02,fine\n2026-01-03,2026-01-03 00:30:00,x3,fine\n";
    for on in [
        "cast(a.at as date) = d.day",
        "cast(a.at as date) = cast(d.at as date)",
        "cast(ltrim(a.nr, 'x') as int) = cast(ltrim(d.nr, 'x') as int)",
    ] {
        let sql = format!(
            "select a.id, nullif(d.name, 'bad') as name from {{{{ source('raw', 'a') }}}} a left join {{{{ source('raw', 'd') }}}} d on {on}"
        );
        let found = model(&[("a", moments), ("d", days)], &sql, "name", "not_null");
        assert!(found.contains("starts at model.m\n") && found.contains("- m makes name itself, and leaves it empty"), "{on}\n{found}");
    }
    let sql = "select a.id, d.name from {{ source('raw', 'a') }} a left join {{ source('raw', 'd') }} d on cast(a.at as date) = d.day";
    says(
        &model(&[("a", moments), ("d", &(days.to_string() + "2026-01-01,2026-01-01 00:30:00,x1,again\n"))], sql, "id", "unique"),
        "unique on m.id
         m.id 2/4 < raw.d.day 2/4
         starts at source.raw.d
         - id 1 is in m more than once.
         - m puts raw.a together with raw.d by at = day, and that has more than one row for 2026-01-01.
         - It's already in raw.d (raw/d.csv) more than once. Those rows aren't the same: they have another name.",
    );

    // There's a union in there as well, but that isn't why.
    let rows = &[("a", "id\n1\n2\n3\n"), ("b", "id,name\n1,x\n2,y\n3,z\n"), ("c", "a_id,n\n1,5\n1,6\n2,7\n3,8\n")];
    let sql = "with two as (select 1 as one union all select 2) select a.id, b.name, c.n from {{ source('raw', 'a') }} a
               join {{ source('raw', 'b') }} b on b.id = a.id join {{ source('raw', 'c') }} c on c.a_id = a.id where exists (select 1 from two)";
    let found = model(rows, sql, "id", "unique");
    assert!(found.contains("starts at source.raw.c\n") && found.contains("together with raw.c by id = a_id"), "{found}");
    // The number is made from two tables, so one of them doesn't say which row it is.
    let rows = &[("a", "customer,product\n1,7\n1,8\n2,8\n2,9\n"), ("b", "id,name\n7,x\n7,y\n8,z\n9,w\n")];
    let sql = "select a.customer || '-' || b.id as k, a.customer from {{ source('raw', 'a') }} a join {{ source('raw', 'b') }} b on b.id = a.product";
    let found = model(rows, sql, "k", "unique");
    assert!(found.contains("gets as far as model.m\n") && !found.contains("Together, those are"), "{found}");
    // Most customers buy something more than once.
    says(
        &model(
            &[("a", "nr,customer,product\n1,1,7\n2,1,7\n3,2,8\n4,2,8\n5,3,9\n")],
            "select customer || '-' || product as k from {{ source('raw', 'a') }}",
            "k",
            "unique",
        ),
        "unique on m.k
         m.k 4/5
         starts at model.m
         - 2 values of k are in m more than once: 1-7, 2-8.
         - m makes k from customer and product, and raw.a has several rows for most of those. So m has to put them together.",
    );

    // Two columns say this, and the model does something with both.
    let table = |sql: &str| format!("{{{{ config(materialized='table') }}}} select id, {sql} from {{{{ source('raw', 'a') }}}}");
    let found = model(
        &[("a", "id,note,price\n1,N/A,5\n2,fine, N/A \n")],
        &table("upper(note) as note, cast(trim(price) as int) as price"),
        "id",
        "not_null",
    );
    assert!(found.contains("- I can't tell which N/A that's about"), "{found}");
    // A check can have columns that the machine doesn't have.
    let net = "{% test net(model) %}select *, amount - tax as net from {{ model }} where amount < tax{% endtest %}";
    let dir = one_model(&[("a", "id,amount,tax\n1,10,2\n2,1,3\n")], "select * from {{ source('raw', 'a') }}", "net", "net");
    write(dir.path(), "macros/net.sql", net);
    write(dir.path(), "models/schema.yml", "models:\n  - name: m\n    data_tests: [{net: {column_name: net}}]\n");
    write(dir.path(), "macros/net.sql", &net.replace("(model)", "(model, column_name)"));
    let found = text(trail(dir.path(), None).as_ref());
    assert!(found.contains(" found 1 row.") && !found.contains("Error"), "{found}");
}

#[test]
fn looks_again_before_it_blames_anything() {
    let table = "{{ config(materialized='table') }}";
    let copy = format!("{table} select * from {{{{ source('raw', 'a') }}}}");
    // Someone corrected the raw data, which only looks as if the model writes it in another way.
    let dir = one_model(&[("a", "id,code\n1,PAID\n2,open\n")], &copy, "code", &listed("paid, open"));
    trail(dir.path(), None).unwrap();
    write(dir.path(), "raw/a.csv", "id,code\n1,paid\n2,open\n");
    is(
        Engine::open(dir.path()).unwrap().trail(None).unwrap().as_ref(),
        "accepted_values on m.code
         m.code 1/2
         gets as far as model.m
         - 1 row in m has a code that isn't in the list: PAID. The list has paid, open.
         - In what m is made from, that's not so any more. So the data changed since the last run. Run the factory again.",
    );
    // Another time of the day can also be why.
    let timed = |sql: &str| {
        let dir = one_model(&[("a", "id,code\n1,X\n2,ok\n")], &format!("{copy} where {sql}"), "code", &listed("ok"));
        trail(dir.path(), None).unwrap();
        write(dir.path(), "raw/a.csv", "id,code\n1,ok\n2,ok\n");
        Engine::open(dir.path()).unwrap().trail(None).unwrap().unwrap().said[1].clone()
    };
    assert!(
        timed("now () > date '2020-01-01'")
            .ends_with("So the data changed since the last run, or that's because of now(). Run the factory again.")
    );
    assert!(timed("Current_Date > '2020-01-01'").ends_with(", or that's because of current_date. Run the factory again."));
    assert!(timed("'known (now)' <> code -- and not now()").ends_with("So the data changed since the last run. Run the factory again."));
    // Or only half of it.
    let dir = one_model(&[("a", "id,code\n1,X\n2,X\n3,Y\n4,Y\n5,ok\n")], &copy, "code", &listed("ok"));
    trail(dir.path(), None).unwrap();
    write(dir.path(), "raw/a.csv", "id,code\n1,X\n2,X\n3,ok\n4,ok\n5,ok\n");
    let found = text(Engine::open(dir.path()).unwrap().trail(None).unwrap().as_ref());
    assert!(!found.contains("starts at"), "{found}");

    // Most of these are fine until the model writes them in small letters, and one is wrong anyway.
    let rows = "id,code\n".to_string() + &(1..100).map(|i| format!("{i},Pending\n")).collect::<String>() + "100,bad\n";
    let found = model(&[("a", &rows)], "select id, lower(code) as code from {{ source('raw', 'a') }}", "code", &listed("Pending, Active"));
    assert!(
        found.contains("gets as far as model.m\n") && found.contains("code says Pending, bad. m writes them in another way."),
        "{found}"
    );

    // One of these is always empty, so it's about the other one.
    let rows = "id,nick,name\n1,,Ann\n2,,Bob\n3,,\n4,,Dan\n";
    says(
        &model(&[("a", rows)], "select id, coalesce(nick, name) as name from {{ source('raw', 'a') }}", "name", "not_null"),
        "not_null on m.name
         m.name 1/4 < raw.a.name 1/4
         starts at source.raw.a
         - 1 row in m has no name.
         - name is already empty in raw.a (raw/a.csv), in 1 of the 4 rows.",
    );
    // Only the rows without a mail are in the other table. So nothing shows that the mail comes from there.
    let sql = "select columns('^(id|mail)$') from (select a.id, coalesce(a.address, b.mail) as mail
               from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on b.id = a.id)";
    let found = model(&[("a", "id,address\n1,x@y\n2,\n3,z@y\n"), ("b", "id,mail\n2,\n")], sql, "mail", "not_null");
    assert!(found.contains("m.mail 1/3 < raw.a.address 1/3\n"), "{found}");

    // Nothing gets through, so the values in there don't say where they come from.
    let customers = |rows: &str, sql: &str| {
        let dir = one_model(
            &[("a", "id,customer\n1,1\n2,2\n"), ("b", rows)],
            "select id, customer from {{ source('raw', 'a') }}",
            "customer",
            "{relationships: {arguments: {to: ref('b'), field: id}}}",
        );
        write(dir.path(), "models/b.sql", sql);
        text(trail(dir.path(), None).as_ref())
    };
    let sql = "select id, name from {{ source('raw', 'b') }} where name = 'nobody'";
    says(
        &customers("id,name\n1,Ann\n2,Bob\n", sql),
        "relationships on m.customer
         m.customer 2/2 < raw.a.customer 2/2
         not in b.id < raw.b.id
         starts at model.b
         - 2 rows in m have a customer that b doesn't have: 1, 2.
         - They come from customer in raw.a (raw/a.csv), where 2 of the 2 rows have them.
         - raw.b (raw/b.csv) does have them, but b leaves them out.",
    );
    let found = customers("id,name\n7,Ann\n8,Bob\n", sql);
    assert!(found.contains("- raw.b (raw/b.csv) has no row for them. So either some rows are missing there"), "{found}");
    // It makes them itself, and maybe not all of them.
    let found = customers("id,name\n1,Ann\n2,Bob\n", "select id * 10 as id, name from {{ source('raw', 'b') }}");
    assert!(found.contains("gets as far as source.raw.a\n") && found.contains("What it has is made in models/b.sql."), "{found}");

    // It only follows some of these, so it can't say which one is the first.
    let sql = "select a.code, a.at, r.i from {{ source('raw', 'a') }} a, range(60000) r(i)";
    let found =
        model(&[("a", "code,at\nX,2026-01-05 08:00:00\nX,2026-01-07 08:00:00\nok,2026-01-01 08:00:00\n")], sql, "code", &listed("ok"));
    assert!(
        found.contains("m.code 120000/180000 < raw.a.code 2/3\nstarts at source.raw.a\n") && !found.contains("The first one"),
        "{found}"
    );
}

/// Two things can be equally often somewhere, or say the same, without having anything to do with each other.
#[test]
fn never_takes_a_coincidence_for_the_cause() {
    let raw = |name: &str| format!("{{{{ source('raw', '{name}') }}}}");
    let (a, b, c) = (raw("a"), raw("b"), raw("c"));
    // As many rows have no number to look with as there are rows without a name, but the model leaves those out.
    let rows = (1..=6).map(|i| format!("{i},9{i},true\n1{i},,false\n")).collect::<String>();
    let tables = [("a", &*format!("id,b_id,is_on\n{rows}21,1,true\n22,2,true\n")), ("b", "id,name\n1,x\n2,y\n")];
    let sql = format!("select b.name from {a} a left join {b} b on a.b_id = b.id where");
    let found = model(&tables, &format!("{sql} a.is_on"), "name", "not_null");
    assert!(found.contains("starts at source.raw.a\n") && found.contains("there's no row for 91, 92, 93 and 3 more there"), "{found}");
    let found = model(&tables, &format!("{sql} not a.is_on or a.id > 20"), "name", "not_null");
    assert!(found.contains("starts at source.raw.a\n") && found.contains("for these rows there's no b_id to look with"), "{found}");
    // All of these end up in a single row, so it can be because of any of them.
    let rows = (2..=30).map(|i| format!("{i},77,1\n")).collect::<String>();
    let tables = [("a", &*format!("id,b_id,n\n1,,1\n{rows}31,1,1\n32,2,1\n")), ("b", "id,name\n1,x\n2,y\n")];
    let sql = format!("select b.name, sum(a.n) as n from {a} a left join {b} b on a.b_id = b.id group by 1");
    let found = model(&tables, &sql, "name", "not_null");
    assert!(found.contains("gets as far as") && !found.contains("no b_id to look with"), "{found}");

    // Nearly all of these rows have the same number, and that one is already there more than once. The model makes the other one.
    let ids = format!("id,x\n{}21,1\n22,2\n35,3\n41,4\n51,5\n61,6\n71,7\n", (1..=40).map(|i| format!("11,{i}\n")).collect::<String>());
    let found = model(&[("a", &ids)], &format!("select id // 10 as k, id from {a}"), "k", "unique");
    assert!(found.contains("gets as far as model.m\n") && found.contains("- m makes k itself, out of id"), "{found}");
    // There's one that's double here and one that's double there, but not the same one.
    let sql = format!("select nullif(id, 0) % 10 as k from {a}");
    let found = model(&[("a", "id\n0\n0\n11\n21\n")], &sql, "k", "unique");
    assert!(found.contains("starts at model.m\n") && found.contains("- m makes k itself, out of id"), "{found}");
    let found = model(&[("a", "id\n3\n3\n11\n22\n")], &sql, "k", "unique");
    assert!(found.contains("starts at source.raw.a\n") && found.contains("- It's already in raw.a (raw/a.csv) more than once."), "{found}");
    // A table where it only looks something up has each of them once too.
    let people = "customer_id,name\n1,p\n2,q\n3,r\n4,s\n5,t\n6,u\n";
    let sql = format!(
        "with o as (select customer_id from {a} union all select customer_id from {b})
         select customer_id, name from o join {c} c using (customer_id)"
    );
    let tables = [("a", "customer_id\n1\n2\n3\n"), ("b", "customer_id\n2\n3\n4\n5\n"), ("c", people)];
    let found = model(&tables, &sql, "customer_id", "unique");
    assert!(found.contains("- 2, 3 are in both raw.b (raw/b.csv) and raw.a (raw/a.csv), and m has the rows of both."), "{found}");
    // Only one of these has something to look with, and nothing else is double because of that.
    let sql = format!("select a.id, b.name, c.at from {a} a left join {b} b on a.b_id = b.id left join {c} c on true");
    let tables = [("a", "id,b_id\n1,\n2,\n3,\n4,7\n"), ("b", "id,name\n7,x\n7,y\n8,z\n9,w\n"), ("c", "at\n08:00\n09:00\n")];
    let found = model(&tables, &sql, "id", "unique");
    assert!(found.contains("starts at model.m\n") && !found.contains("together with raw.b"), "{found}");
    // The same for text that can't be a number.
    let sql = format!("select a.id, b.name, c.at from {a} a left join {b} b on try_cast(a.code as bigint) = b.id left join {c} c on true");
    let tables = [("a", "id,code\n1,x\n2,y\n3,z\n4,7\n"), ("b", "id,name\n7,x\n7,y\n8,z\n9,w\n"), ("c", "at\n08:00\n09:00\n")];
    let found = model(&tables, &sql, "id", "unique");
    assert!(found.contains("starts at model.m\n") && !found.contains("together with raw.b"), "{found}");
    // It has to put these together, and it does. So they're double for another reason.
    let sql = format!(
        "with sums as (select customer, sum(n) as n from {a} group by 1) select customer, n, b.at from sums left join {b} b using (customer)"
    );
    let tables = [("a", "customer,n\n1,1\n1,2\n2,3\n2,4\n3,5\n3,6\n4,1\n"), ("b", "customer,at\n1,x\n1,y\n2,x\n3,x\n4,z\n")];
    let found = model(&tables, &sql, "customer", "unique");
    assert!(found.contains("starts at source.raw.b\n") && found.contains("together with raw.b by customer"), "{found}");
    // One of the three has it too, but the model leaves that row out.
    let sql = format!(
        "select id from {a} union all select id from {b} where not is_test union all select id from {c} union all select id from {c} where id < 3"
    );
    let tables = [("a", "id\n1\n5\n6\n"), ("b", "id,is_test\n1,true\n7,false\n8,false\n"), ("c", "id\n1\n9\n10\n")];
    let found = model(&tables, &sql, "id", "unique");
    assert!(found.contains("starts at model.m\n") && !found.contains("has the rows of"), "{found}");

    // The text that isn't a number is in another column as well.
    let table = |sql: &str| format!("{{{{ config(materialized='table') }}}} select id, trim(notes) as notes, {sql} from {a}");
    let found = model(&[("a", "id,notes,code\n1, BAD ,bad\n2,x,5\n")], &table("cast(upper(code) as int) as n"), "n", "not_null");
    assert!(found.contains("gets as far as model.m\n") && found.contains("but I can't tell whether it comes from there"), "{found}");
    let found = model(&[("a", "id,notes,code\n1,x, BAD \n2,x,5\n")], &table("cast(trim(code) as int) as n"), "n", "not_null");
    assert!(found.contains("starts at source.raw.a\n") && found.contains("- It comes from code in raw.a"), "{found}");
    // dbt calls the number of rows with a value the same as this column.
    let sql = format!("select id, n_records from {a}");
    let found = model(&[("a", "id,n_records\n1,5\n2,5\n3,7\n")], &sql, "n_records", &listed("5"));
    assert!(found.contains("m.n_records 1/3 < raw.a.n_records 1/3\nstarts at source.raw.a\n"), "{found}");
    // The only row there is.
    let found = model(&[("a", "id,code\n1,X\n")], &format!("select id, code from {a}"), "code", &listed("ok"));
    assert!(found.contains("- It comes from code in raw.a (raw/a.csv), where the only row has it."), "{found}");
    // A number that the model writes as text, and nothing says which row it is.
    let found =
        model(&[("a", "id\n1\n1\n2\n9\n")], &format!("select distinct cast(id as varchar) as k from {a}"), "k", &listed("'1', '2'"));
    assert!(found.contains("starts at source.raw.a\n") && found.contains("- It comes from id in raw.a"), "{found}");
    let sql = format!("select cast(code as varchar) as status from {a}");
    let found = model(&[("a", "code\n200\n200\n404\n999\n")], &sql, "status", &listed("'200', '404'"));
    assert!(found.contains("starts at source.raw.a\n") && found.contains("- It comes from code in raw.a"), "{found}");
}

/// Nearly all of the rows further back can still be only a few of the rows that it's about.
#[test]
fn counts_the_rows_that_it_began_with() {
    let sources = |tables: &str| {
        let list: Vec<String> = tables.chars().map(|name| format!("{{name: {name}}}")).collect();
        format!("sources:\n  - name: raw\n    meta: {{external_location: \"raw/{{name}}.csv\"}}\n    tables: [{}]\n", list.join(", "))
    };
    // The last one is double because of another model, and then it's in a great many rows.
    let ids = format!("id\n{}10\n", (1..=9).map(|i| format!("{i}\n{i}\n")).collect::<String>());
    let dir = project(&[
        ("raw/a.csv", &ids),
        ("models/sources.yml", &sources("a")),
        ("models/mid.sql", "select id from {{ source('raw', 'a') }} union all select 10 as id"),
        ("models/m.sql", "select id from {{ ref('mid') }}, range(500) r(i) where i = 0 or id = 10"),
        ("models/schema.yml", &checked("m", "id", "unique")),
    ]);
    tells(
        &dir,
        None,
        "unique on m.id
         m.id 1018/1018 < mid.id 20/20 < raw.a.id 18/19
         gets as far as source.raw.a
         - 10 values of id are in m more than once: 10, 1, 2 and 7 more.
         - With each of them only once in mid, m would still have some of them more than once.
         - With each of them only once in raw.a (raw/a.csv), mid would still have some of them more than once.
         - Nearly all of them are already in raw.a (raw/a.csv) more than once. Those rows are exactly the same.",
    );
    // Most orders are from the one customer that another model gives this.
    let orders: String = (1..=100).map(|i| format!("{i},{}\n", if i > 91 { i - 90 } else { 1 })).collect();
    let customers: String = (2..=10).map(|i| format!("{i},XX\n")).collect();
    let dir = project(&[
        ("raw/a.csv", &format!("id,b_id\n{orders}101,11\n102,12\n103,13\n")),
        ("raw/b.csv", &format!("id,country\n1,DK\n{customers}11,DK\n12,SE\n13,FI\n")),
        ("models/sources.yml", &sources("ab")),
        ("models/b.sql", "select id, case when id = 1 then 'XX' else country end as country from {{ source('raw', 'b') }}"),
        ("models/m.sql", "select a.id, b.country from {{ source('raw', 'a') }} a left join {{ ref('b') }} b on a.b_id = b.id"),
        ("models/schema.yml", &checked("m", "country", &listed("DK, SE, FI"))),
    ]);
    let found = text(trail(dir.path(), None).as_ref());
    assert!(found.contains("m.country 100/103 < b.country 10/13 < raw.b.country 9/13\ngets as far as source.raw.b\n"), "{found}");

    // Several rows can look the same, and only some of them are still like that.
    let sql = "{{ config(materialized='table') }} select region, nullif(amount, -1) as amount from {{ source('raw', 'a') }}";
    let dir = one_model(&[("a", &format!("region,amount\n{}south,2\n", "north,-1\n".repeat(5)))], sql, "amount", "not_null");
    assert!(trail(dir.path(), None).is_some_and(|trail| trail.found && trail.cause == "model.m"));
    write(dir.path(), "raw/a.csv", &format!("region,amount\nnorth,-1\n{}south,2\n", "north,1\n".repeat(4)));
    let found = text(Engine::open(dir.path()).unwrap().trail(None).unwrap().as_ref());
    assert!(found.contains("gets as far as model.m\n") && found.contains("that's only so for some of them now."), "{found}");
    // Each of these has one of the new ones.
    let dir = project(&[
        ("raw/a.csv", "id,b_id\n1,1\n2,8\n3,9\n"),
        ("raw/b.csv", "id\n1\n2\n"),
        ("raw/c.csv", "id\n3\n"),
        ("models/sources.yml", &sources("abc")),
        (
            "models/b.sql",
            "{{ config(materialized='table') }} select id from {{ source('raw', 'b') }} union all select id from {{ source('raw', 'c') }}",
        ),
        ("models/m.sql", "select id, b_id from {{ source('raw', 'a') }}"),
        ("models/schema.yml", &checked("m", "b_id", "{relationships: {arguments: {to: ref('b'), field: id}}}")),
    ]);
    trail(dir.path(), None).unwrap();
    write(dir.path(), "raw/b.csv", "id\n1\n2\n8\n");
    write(dir.path(), "raw/c.csv", "id\n3\n9\n");
    let found = text(Engine::open(dir.path()).unwrap().trail(None).unwrap().as_ref());
    assert!(found.contains("- raw.b (raw/b.csv) does have 1 of them, and b gets that one when it's built again. So the data"), "{found}");
    // Now one of the tables has both.
    write(dir.path(), "raw/b.csv", "id\n1\n2\n8\n9\n");
    write(dir.path(), "raw/c.csv", "id\n3\n");
    let engine = Engine::open(dir.path()).unwrap();
    let found = text(engine.trail(None).unwrap().as_ref());
    assert!(found.contains("- raw.b (raw/b.csv) does have them, and b gets them when it's built again. So the data"), "{found}");
}

/// A table can miss some of them, and leave out the rest.
/// What's double further back can be gone in between, and then something else makes it double again.
#[test]
fn never_blames_double_rows_that_were_gone_in_between() {
    let twice = |from: usize, to: usize, times: usize| (from..=to).map(|i| format!("{i}\n").repeat(times)).collect::<String>();
    // The model takes them out itself. And then it puts every row together with two others.
    let found = model(
        &[("a", &format!("id\n{}", twice(1, 3, 2))), ("b", "x\n1\n2\n")],
        "select d.id from (select distinct id from {{ source('raw', 'a') }}) d cross join {{ source('raw', 'b') }} b",
        "id",
        "unique",
    );
    assert!(found.contains("gets as far as model.m\n") && !found.contains("< raw.a"), "{found}");
    // The same, but with an id that's made out of two columns.
    let found = model(
        &[("a", "x,y\n1,a\n1,a\n2,a\n2,a\n3,b\n"), ("b", "n\n1\n2\n")],
        "select d.id from (select distinct x || '-' || y as id from {{ source('raw', 'a') }}) d cross join {{ source('raw', 'b') }} b where d.id <> '3-b'",
        "id",
        "unique",
    );
    assert!(found.contains("gets as far as model.m\n") && !found.contains("< raw.a"), "{found}");
    // Both of them have something to do with it, and each is only enough for some of the ids.
    says(
        &model(
            &[("a", &format!("id\n{}", twice(1, 10, 2))), ("b", &format!("a_id\n{}{}", twice(1, 5, 2), twice(6, 20, 1)))],
            "select a.id from {{ source('raw', 'a') }} a join {{ source('raw', 'b') }} b on a.id = b.a_id",
            "id",
            "unique",
        ),
        "unique on m.id
         m.id 30/30 < raw.a.id 20/20
         gets as far as source.raw.a
         - 10 values of id are in m more than once: 1, 2, 3 and 7 more.
         - With each of them only once in raw.a (raw/a.csv), m would still have some of them more than once.
         - They're already in raw.a (raw/a.csv) more than once. Those rows are exactly the same.",
    );
    // At every step it's nine of ten, but these aren't the same ones.
    let dir = one_model(&[("a", &format!("id\n{}{}", twice(1, 9, 1), twice(10, 100, 2)))], "", "id", "unique");
    write(
        dir.path(),
        "models/mid.sql",
        "select id from {{ source('raw', 'a') }} where id between 10 and 90 union all select distinct id from {{ source('raw', 'a') }}
         where id not between 10 and 90 union all select id from {{ source('raw', 'a') }} where id < 10",
    );
    write(dir.path(), "models/m.sql", "select id from {{ ref('mid') }} union all select id from {{ ref('mid') }} where id > 90");
    let found = text(trail(dir.path(), None).as_ref());
    assert!(found.contains("m.id 200/200 < mid.id 180/190 < raw.a.id 162/191\ngets as far as source.raw.a\n"), "{found}");
    // One of the three has them twice already. So the other two aren't the only reason.
    let union = "select id from {{ source('raw', 'a') }} union all select id from {{ source('raw', 'b') }} union all select id from {{ source('raw', 'c') }}";
    let (once, more) = (format!("id\n{}", twice(1, 5, 1)), format!("id\n{}", twice(1, 5, 2)));
    let found = model(&[("a", &once), ("b", &more), ("c", &once)], union, "id", "unique");
    assert!(!found.contains("m has the rows of all of those"), "{found}");
    // Without the first one, the other two only look something up in it.
    let sql = "select a.id from {{ source('raw', 'a') }} a union all select a.id from {{ source('raw', 'a') }} a join {{ source('raw', 'b') }} b using (id)
               union all select a.id from {{ source('raw', 'a') }} a join {{ source('raw', 'c') }} c using (id)";
    let found = model(&[("a", &once), ("b", &once), ("c", &once)], sql, "id", "unique");
    assert!(!found.contains("m has the rows of all of those"), "{found}");
    // Each of the two has another one twice. Together that's too many.
    let one_more = |id: usize| format!("id\n{}{id}\n", twice(1, 15, 1));
    let both = "select id from {{ source('raw', 'a') }} union all select id from {{ source('raw', 'b') }}";
    let found = model(&[("a", &one_more(1)), ("b", &one_more(2))], both, "id", "unique");
    assert!(!found.contains("starts at"), "{found}");
    // Most of the values aren't numbers, so they can't come from this table.
    let codes: String = (0..10).map(|i| format!("c{i}\nc{i}\n")).collect();
    let sql = "select cast(id as varchar) as code from {{ source('raw', 'a') }} union all select code from {{ source('raw', 'b') }}";
    let found = model(&[("a", &format!("id\n{}", twice(1, 9, 100))), ("b", &format!("code\n{codes}"))], sql, "code", "unique");
    assert!(!found.contains("starts at"), "{found}");
}

#[test]
fn half_of_it_is_not_where_it_starts() {
    let rows = |ids: &str| ids.split(' ').map(|id| format!("{id}\n")).collect::<String>();
    let found = |missing: &str| {
        let dir = project(&[
            ("raw/a.csv", &format!("b_id\n1\n{}", rows(missing))),
            ("raw/b.csv", &format!("id,is_on\n1,true\n{}", rows("20 21 22 23 24 25 26 27 28 29").replace('\n', ",false\n"))),
            (
                "models/sources.yml",
                "sources:\n  - name: raw\n    meta: {external_location: \"raw/{name}.csv\"}\n    tables: [{name: a}, {name: b}]\n",
            ),
            ("models/b.sql", "select id from {{ source('raw', 'b') }} where is_on"),
            ("models/m.sql", "select b_id from {{ source('raw', 'a') }}"),
            ("models/schema.yml", &checked("m", "b_id", "{relationships: {arguments: {to: ref('b'), field: id}}}")),
        ]);
        text(trail(dir.path(), None).as_ref())
    };
    let half = found("20 21 30 31");
    assert!(half.contains("gets as far as source.raw.a\n") && half.contains("does have 2 of them, but b leaves those out."), "{half}");
    let most = found("20 21 22 23 24 25 26 27 28 29 30");
    assert!(most.contains("starts at model.b\n") && most.contains("does have 10 of them, but b leaves those out."), "{most}");
    let few = found("20 30 31 32 33 34 35 36 37 38 39 40");
    assert!(few.contains("starts at source.raw.a\n") && few.contains("does have 1 of them, but b leaves that one out."), "{few}");
}

/// The data can be other data by now, and a later run can add something else than the first one.
#[test]
fn a_run_is_not_the_same_every_time() {
    // The model isn't to blame for what isn't in that table any more.
    let sql = "{{ config(materialized='table') }} select a.id, b.name from {{ source('raw', 'a') }} a left join {{ source('raw', 'b') }} b on a.b_id = b.id";
    let dir = one_model(&[("a", "id,b_id\n1,7\n2,8\n"), ("b", "id,name\n7,x\n7,y\n8,z\n")], sql, "id", "unique");
    assert!(trail(dir.path(), None).is_some_and(|trail| trail.found && trail.cause == "source.raw.b"));
    write(dir.path(), "raw/b.csv", "id,name\n7,x\n9,y\n8,z\n");
    says(
        &text(Engine::open(dir.path()).unwrap().trail(None).unwrap().as_ref()),
        "unique on m.id
         m.id 2/3
         gets as far as model.m
         - id 1 is in m more than once.
         - In what m is made from, that's not so any more. So the data changed since the last run. Run the factory again.",
    );
    // With another first run, it's still about the rows that both of them add.
    for (keep, those) in
        [("true", "6 values of id are in m more than once: 1, 2, 3 and 3 more."), ("id > 5", "id 6 is in m more than once.")]
    {
        let sql = "{{ config(materialized='incremental') }} select id from {{ source('raw', 'a') }} {% if is_incremental() %} where ";
        let dir = one_model(&[("a", "id\n1\n2\n3\n4\n5\n6\n")], &format!("{sql}{keep} {{% endif %}}"), "id", "unique");
        run(&Engine::open(dir.path()).unwrap(), RunRequest::default());
        let found = text(trail(dir.path(), None).as_ref());
        assert!(
            found.contains("starts at model.m\n") && found.contains(those) && found.contains("has no unique_key, so a later run"),
            "{found}"
        );
    }
    // Nobody can say what this one would do now.
    let dir = project(&[
        ("raw/a.csv", "b_id\n1\n9\n"),
        ("raw/b.csv", "id\n1\n"),
        (
            "models/sources.yml",
            "sources:\n  - name: raw\n    meta: {external_location: \"raw/{name}.csv\"}\n    tables: [{name: a}, {name: b}]\n",
        ),
        ("models/b.sql", "{{ config(materialized='table') }} select cast(id as int) as id from {{ source('raw', 'b') }}"),
        ("models/m.sql", "select b_id from {{ source('raw', 'a') }}"),
        ("models/schema.yml", &checked("m", "b_id", "{relationships: {arguments: {to: ref('b'), field: id}}}")),
    ]);
    trail(dir.path(), None).unwrap();
    write(dir.path(), "raw/b.csv", "id\n1\n9\nBAD\n");
    says(
        &text(Engine::open(dir.path()).unwrap().trail(None).unwrap().as_ref()),
        "relationships on m.b_id
         m.b_id 1/2 < raw.a.b_id 1/2
         not in b.id < raw.b.id
         gets as far as model.b
         - 1 row in m has a b_id that b doesn't have: 9.
         - It comes from b_id in raw.a (raw/a.csv), where 1 of the 2 rows has it.
         - raw.b (raw/b.csv) does have it, but b doesn't. I can't tell whether it leaves something out, or whether the data changed since the last run.",
    );
}
