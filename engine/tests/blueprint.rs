//! Whether a database can be written down and made again somewhere else. These need a Postgres in GREMLIN_TEST_DB.

mod lab;

use gremlin::{
    blueprint::{self, Blueprint, plainly},
    postgres::{Address, Name},
};
use lab::Shelf;

const EVERYTHING: &str = r#"
    CREATE SCHEMA bronze; CREATE SCHEMA silver; CREATE SCHEMA "Odd one"; COMMENT ON SCHEMA silver IS 'It''s clean';
    CREATE TYPE silver.mood AS ENUM ('good', 'it''s bad');
    CREATE TYPE silver.pair AS (a int, b varchar(3)); CREATE TYPE silver.sorted AS (a text COLLATE "C", b text);
    CREATE DOMAIN silver.amount AS numeric(10, 2) NOT NULL DEFAULT 0 CONSTRAINT "not below" CHECK (VALUE >= 0);
    CREATE FUNCTION silver.clean(t text, n int DEFAULT 2) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT upper(trim(t)) || n $$;
    COMMENT ON FUNCTION silver.clean IS 'Cleans';
    CREATE SEQUENCE silver.numbers AS int START 5 INCREMENT 5 MAXVALUE 1000 CYCLE;
    SELECT nextval('silver.numbers'), nextval('silver.numbers');
    CREATE TABLE silver.customers (id int GENERATED ALWAYS AS IDENTITY (START WITH 10), name varchar(20) COLLATE "C" NOT NULL,
        mood silver.mood DEFAULT 'good', pair silver.pair, PRIMARY KEY (id), UNIQUE (name));
    INSERT INTO silver.customers (name, pair) SELECT 'c' || i, ROW(i, 'x'::varchar(3))::silver.pair FROM generate_series(1, 5) i;
    CREATE TABLE silver.orders (
        id bigserial, "Customer Id" int REFERENCES silver.customers (id) ON DELETE CASCADE DEFERRABLE, amount silver.amount,
        double numeric GENERATED ALWAYS AS (amount * 2) STORED, note text DEFAULT silver.clean(' a '), number int DEFAULT nextval('silver.numbers'),
        at timestamptz DEFAULT now(), day date, ratio float8, raw bytea, more jsonb, tags text[],
        CONSTRAINT positive CHECK (ratio > 0), EXCLUDE USING btree (id WITH =)
    ) WITH (fillfactor = 70);
    ALTER TABLE silver.orders ADD PRIMARY KEY (id), ALTER note SET STORAGE EXTERNAL;
    CREATE INDEX by_day ON silver.orders (day DESC, silver.clean(note)) WHERE amount > 1;
    CREATE UNIQUE INDEX "By number" ON silver.orders USING btree (id) INCLUDE (amount);
    CREATE STATISTICS silver.together ON day, ratio FROM silver.orders;
    COMMENT ON TABLE silver.orders IS 'Orders'; COMMENT ON COLUMN silver.orders."Customer Id" IS 'Who''s it';
    INSERT INTO silver.orders ("Customer Id", amount, day, ratio, raw, more, tags)
        SELECT 9 + i % 5 + 1, i / 3.0, date '2026-01-01' + i, i / 7.0, decode('00ff', 'hex'), jsonb_build_object('a', i), ARRAY['x', NULL, 'a\b"']
        FROM generate_series(1, 200) i;
    INSERT INTO silver.orders (amount, note, at) VALUES (3, E'a\tb\nc\\N', '2026-03-29 02:30+01'), (4, '\N', 'infinity');
    CREATE FUNCTION silver.touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.note := 'touched'; RETURN NEW; END $$;
    CREATE TRIGGER touch BEFORE UPDATE OF amount ON silver.orders FOR EACH ROW WHEN (NEW.amount > 5) EXECUTE FUNCTION silver.touch();
    ALTER TABLE silver.orders DISABLE TRIGGER touch;
    CREATE VIEW silver.zz AS SELECT id, amount FROM silver.orders WHERE day > '2026-02-01';
    CREATE VIEW silver.aa WITH (security_barrier = true) AS SELECT count(*) AS n, silver.clean('x') AS c FROM silver.zz;
    COMMENT ON VIEW silver.aa IS 'A view'; COMMENT ON COLUMN silver.aa.n IS 'How many';
    CREATE MATERIALIZED VIEW silver.stored AS SELECT day, sum(amount) AS total FROM silver.orders GROUP BY 1;
    CREATE UNIQUE INDEX ON silver.stored (day);
    CREATE MATERIALIZED VIEW silver.later AS SELECT day FROM silver.stored WITH NO DATA;
    CREATE SEQUENCE silver.tens; CREATE TABLE silver.tenfold (id int DEFAULT nextval('silver.tens') * 10, note text);
    ALTER SEQUENCE silver.tens OWNED BY silver.tenfold.id; INSERT INTO silver.tenfold (note) VALUES ('a'), ('b');
    CREATE FUNCTION silver.all_aa() RETURNS SETOF silver.aa LANGUAGE sql AS $$ SELECT * FROM silver.aa $$;
    SET search_path = silver, public; CREATE DOMAIN silver.feeling AS silver.mood DEFAULT 'good'::mood; RESET search_path;
    CREATE FUNCTION silver.all_orders() RETURNS SETOF silver.orders LANGUAGE sql AS $$ SELECT * FROM silver.orders $$;
    CREATE PROCEDURE silver.nothing(INOUT x int) LANGUAGE plpgsql AS $$ BEGIN x := x + 1; END $$;
    CREATE UNLOGGED TABLE "Odd one"."a.b ""c""" ("select" int, "Dot.dot" text); INSERT INTO "Odd one"."a.b ""c""" VALUES (1, 'x'), (NULL, NULL), (1, 'x');
    CREATE TABLE bronze.nothing ();
    CREATE TABLE bronze.parts (day date, n int) PARTITION BY RANGE (day);
    CREATE TABLE bronze.parts_2026 PARTITION OF bronze.parts FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
    CREATE TABLE bronze.secret (n int); ALTER TABLE bronze.secret ENABLE ROW LEVEL SECURITY;
    GRANT SELECT ON silver.orders TO PUBLIC; GRANT UPDATE (amount) ON silver.orders TO PUBLIC;
"#;

/// Everything in one database, the way another one gets it.
fn again(from: &mut postgres::Client, to: &mut postgres::Client) -> (Blueprint, Blueprint) {
    let first = plainly(from, true, |t| Blueprint::read(t)).unwrap();
    plainly(to, false, |t| {
        let left = first.make(t, |t| {
            for (name, table) in &first.tables {
                plainly(from, true, |out| blueprint::pour(out, name, t, name, &table.filled("")))?;
            }
            Ok(())
        })?;
        let left: Vec<String> = left.into_iter().map(|(item, why)| format!("{}: {why}", item.about)).collect();
        assert_eq!(left, Vec::<String>::new());
        Ok(())
    })
    .unwrap();
    let second = plainly(to, true, |t| Blueprint::read(t)).unwrap();
    (first, second)
}

#[test]
fn a_database_can_be_made_again() {
    let Some(mut shelf) = Shelf::new() else { return };
    let (mut one, mut two) = (shelf.database("one"), shelf.database("two"));
    one.batch_execute(EVERYTHING).unwrap();
    let (first, second) = again(&mut one, &mut two);

    assert_eq!(first.schemas, second.schemas);
    assert_eq!(first.types, second.types);
    assert_eq!(first.routines, second.routines);
    assert_eq!(first.counters, second.counters);
    assert_eq!(first.owned, second.owned);
    assert_eq!(first.owned[&Name::read("silver.tens")], (Name::read("silver.tenfold"), "id".to_string()));
    assert_eq!(first.views, second.views);
    for (name, table) in &first.tables {
        assert_eq!(Some(table), second.tables.get(name), "{name}");
        assert!(table.is_like(&second.tables[name]));
        let print = |client: &mut postgres::Client| plainly(client, true, |t| blueprint::print(t, name)).unwrap();
        assert_eq!(print(&mut one), print(&mut two), "{name}");
    }
    assert_eq!(first.tables.len(), 8);
    let odd: Vec<String> = first.odd.iter().map(|(name, why)| format!("{name}: {why}")).collect();
    assert_eq!(
        odd,
        [
            "bronze.parts: it's cut into partitions",
            "bronze.parts_2026: it's a part of a table that's cut into partitions",
            "bronze.secret: it has rules for who sees which rows"
        ]
    );
    // The next number is the same one as well.
    let next = |client: &mut postgres::Client| -> (i64, i64) {
        let sql = "INSERT INTO silver.orders (amount) VALUES (1) RETURNING id, number::int8";
        let row = client.query_one(sql, &[]).unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(next(&mut one), next(&mut two));
}

#[test]
fn whats_different_shows() {
    let Some(mut shelf) = Shelf::new() else { return };
    let mut db = shelf.database("one");
    db.batch_execute(
        "CREATE TABLE a (id serial PRIMARY KEY, n int DEFAULT 1); COMMENT ON TABLE a IS 'A'; CREATE INDEX x ON a (n);
         CREATE TABLE b (id serial PRIMARY KEY, n int DEFAULT 1); COMMENT ON TABLE b IS 'B'; CREATE INDEX y ON b (n);
         CREATE TABLE c (id int, n int NOT NULL); INSERT INTO b VALUES (DEFAULT, 7);",
    )
    .unwrap();
    let all = plainly(&mut db, true, |t| Blueprint::read(t)).unwrap();
    let table = |name: &str| &all.tables[&Name::read(name)];
    let (a, b, c) = (table("a"), table("b"), table("c"));
    // Other names, another description and another next number don't make it another kind of table.
    assert!(a.is_like(b) && !a.is_like(c));
    assert_eq!(b.comments(&Name::read("a"), a), ["COMMENT ON TABLE \"public\".\"a\" IS 'B'"]);
    let counts = b.moved_on(a);
    assert_eq!((counts.len(), counts[0].name.to_string().as_str()), (1, "a_id_seq"));
    let mut go = |count: &blueprint::Count| {
        let went = plainly(&mut db, false, |t| count.go(t)).unwrap();
        let row = db.query_one("SELECT last_value, is_called FROM a_id_seq", &[]).unwrap();
        (went, row.get::<_, i64>(0), row.get::<_, bool>(1))
    };
    assert_eq!(go(&counts[0]), (true, 2, false));
    // Someone else was there by now, as far as it knows.
    assert_eq!(go(&counts[0]), (false, 2, false));
    assert_eq!(go(&counts[0].back()), (true, 1, false));
    assert_eq!(
        a.beyond(c),
        [
            "its primary key",
            "the index x",
            "its description",
            "the rule that id is never empty",
            "the value that id gets by itself",
            "the value that n gets by itself"
        ]
    );
    assert_eq!(c.beyond(a), ["the rule that n is never empty"]);
    let hands = &all.hands[&Name::read("a")];
    assert!(!hands.said && hands.rights.is_empty());
    // With a right to only one column, the owner still has all of the usual ones.
    db.batch_execute("GRANT SELECT (n) ON c TO PUBLIC").unwrap();
    let all = plainly(&mut db, true, |t| Blueprint::read(t)).unwrap();
    let hands = &all.hands[&Name::read("c")];
    let owner = |what: &str| hands.rights.iter().any(|right| right.who.as_ref() == Some(&hands.owner) && right.what == what);
    assert!(hands.said && owner("SELECT") && owner("INSERT") && hands.others().count() == 1, "{hands:?}");
}

#[test]
fn a_sequence_can_run_out() {
    let Some(mut shelf) = Shelf::new() else { return };
    let mut db = shelf.database("one");
    db.batch_execute("CREATE SEQUENCE few MAXVALUE 3; SELECT nextval('few'), nextval('few')").unwrap();
    let look = |db: &mut postgres::Client| plainly(db, true, |t| Blueprint::read(t)).unwrap().counters[&Name::read("few")].clone();
    let two = look(&mut db);
    db.batch_execute("SELECT nextval('few')").unwrap();
    let none = look(&mut db);
    db.batch_execute("SELECT setval('few', 2)").unwrap();
    let count = blueprint::Count::new(&two, &none).unwrap();

    // Postgres takes it back with everything else.
    let mut t = db.transaction().unwrap();
    assert!(count.go(&mut t).unwrap());
    t.rollback().unwrap();
    assert_eq!(look(&mut db), two);
    assert!(plainly(&mut db, false, |t| count.go(t)).unwrap());
    let why = db.query_one("SELECT nextval('few')", &[]).unwrap_err();
    assert!(why.as_db_error().unwrap().message().contains("reached maximum"), "{why:?}");
    assert!(plainly(&mut db, false, |t| count.back().go(t)).unwrap());
    assert_eq!(db.query_one("SELECT nextval('few')", &[]).unwrap().get::<_, i64>(0), 3);
}

#[test]
fn reads_another_version_of_postgres_too() {
    let Some(old) = std::env::var("GREMLIN_TEST_OLD_DB").ok() else { return };
    let Some(mut shelf) = Shelf::new() else { return };
    let mut other = Shelf { server: old, made: Vec::new() };
    let (mut one, mut two) = (other.database("one"), shelf.database("two"));
    one.batch_execute(EVERYTHING).unwrap();
    let (first, second) = again(&mut one, &mut two);
    assert_eq!(first.views.keys().collect::<Vec<_>>(), second.views.keys().collect::<Vec<_>>());
    for name in first.tables.keys() {
        let print = |client: &mut postgres::Client| plainly(client, true, |t| blueprint::print(t, name)).unwrap();
        assert_eq!(print(&mut one), print(&mut two), "{name}");
    }
    let _ = Address::parse(&other.server).unwrap();
}
