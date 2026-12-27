//! A project with a production that a test makes for itself, and what someone can do with those two.

use std::collections::BTreeMap;

use gremlin::{
    production::{Entry, What},
    release::{Change, Pad, Stage, State, Wish},
};

use super::{Lab, Shelf};

/// A project, and the production that it's released to.
pub struct Dock {
    pub lab: Lab,
    pub pad: Pad,
    pub real: postgres::Client,
    // The last one, so nobody is connected any more.
    pub shelf: Shelf,
}

pub fn to_prod() -> Wish {
    Wish { target: "prod".into(), no_attacks: true, ..Wish::default() }
}

impl Dock {
    pub fn rehearse(&self, wish: &Wish) -> State {
        self.pad.rehearse(self.pad.start().unwrap(), wish, What::Deploy).unwrap()
    }

    pub fn launch(&self) -> Entry {
        let state = self.pad.state();
        assert_eq!(state.stage, Stage::Ready, "{state:#?}");
        self.pad.launch(self.pad.start().unwrap(), &state.id, "prod").unwrap()
    }

    pub fn deploy(&self) -> (State, Entry) {
        let state = self.rehearse(&to_prod());
        (state, self.launch())
    }

    pub fn refresh(&self) -> (State, Option<Entry>) {
        self.pad.refresh(self.pad.start().unwrap(), "prod").unwrap()
    }

    pub fn undo(&self) -> Result<Entry, String> {
        let line = self.pad.undoable(&self.pad.start().unwrap(), "prod").map_err(|why| format!("{why:#}"))?;
        self.pad.undo(self.pad.start().unwrap(), "prod", &line.entry.id, "prod").map_err(|why| format!("{why:#}"))
    }

    /// One value from production.
    pub fn ask(&mut self, sql: &str) -> String {
        let row = self.real.query_one(&format!("SELECT ({sql})::text"), &[]).unwrap();
        row.get::<_, Option<String>>(0).unwrap_or_default()
    }

    /// Everything in production, in words. Without what Gremlin keeps for itself.
    pub fn all(&mut self) -> String {
        let sql = r"SELECT string_agg(line, chr(10) ORDER BY line) FROM (
            SELECT format('%s %s.%s %s owner %s %s', c.relkind, n.nspname, c.relname,
                (SELECT string_agg(format('%s %s %s', attname, format_type(atttypid, atttypmod), attnotnull), ',' ORDER BY attnum)
                 FROM pg_attribute WHERE attrelid = c.oid AND attnum > 0 AND NOT attisdropped),
                c.relowner::regrole, c.relacl) ||
                CASE WHEN c.relkind IN ('v', 'm') THEN pg_get_viewdef(c.oid)
                     WHEN c.relkind = 'i' THEN pg_get_indexdef(c.oid)
                     WHEN c.relkind = 'r' THEN (xpath('/row/n/text()', query_to_xml(format(
                        'SELECT count(*) || '':'' || coalesce(sum(hashtext(x::text)::bigint), 0) AS n FROM %s x', c.oid::regclass), false, true, '')))[1]::text
                     ELSE '' END AS line
            FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema' AND n.nspname !~ '^gremlin' AND c.relkind IN ('r', 'v', 'm', 'i', 'S')
            UNION ALL
            SELECT format('constraint %s %s %s', conrelid::regclass, conname, pg_get_constraintdef(oid)) FROM pg_constraint WHERE conrelid <> 0
                AND connamespace::regnamespace::text !~ '^(pg_|gremlin|information)'
            UNION ALL
            SELECT format('function %s %s %s', pg_get_functiondef(oid), proowner::regrole,
                (SELECT string_agg(a::text, ',' ORDER BY a::text) FROM unnest(coalesce(proacl, acldefault('f', proowner))) a)) FROM pg_proc WHERE pronamespace::regnamespace::text !~ '^(pg_|gremlin|information)' AND prokind <> 'a'
        ) AS lines";
        self.real.query_one(sql, &[]).unwrap().get::<_, Option<String>>(0).unwrap_or_default()
    }
}

/// Logins that a test made. A server keeps those, also when the test stops halfway.
pub struct Logins {
    pub real: postgres::Client,
    pub names: Vec<String>,
}

impl Drop for Logins {
    fn drop(&mut self) {
        for name in &self.names {
            let _ = self.real.batch_execute(&format!("DROP OWNED BY {name} CASCADE"));
        }
        for name in &self.names {
            let _ = self.real.batch_execute(&format!("DROP ROLE {name}"));
        }
    }
}

/// "changed 100 > 60 -40 +0", for everything that isn't the same.
pub fn cargo(state: &State) -> BTreeMap<String, String> {
    let count = |rows: Option<u64>| rows.map_or("?".into(), |rows| rows.to_string());
    let changed = state.cargo.iter().filter(|item| item.change != Change::Same);
    let line = |item: &gremlin::release::Cargo| {
        let turn = item.leaving.zip(item.arriving).map(|(out, new)| format!(" -{out} +{new}")).unwrap_or_default();
        format!("{:?} {} > {}{turn}", item.change, count(item.before), count(item.after))
    };
    changed.map(|item| (item.name.clone(), line(item))).collect()
}

pub fn lines(state: &State) -> Vec<String> {
    cargo(state).into_iter().map(|(name, line)| format!("{name}: {line}")).collect()
}
