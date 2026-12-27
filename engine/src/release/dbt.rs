//! What's different about a release of a dbt project on Postgres: where it can go, what belongs to a version of it, and what in
//! production it has to do with. dbt builds it in a copy of production, and from there on it goes like someone's own code.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::{commit_of, some};
use crate::{
    dbt::Dbt,
    jinja::asked,
    pipeline::{self, Settings},
    postgres::{Address, Name},
    production::postgres::place,
    project::{Output, Project, Site},
};

/// Whether the project in this folder is one of dbt, instead of someone's own code.
pub fn is_it(folder: &Path) -> bool {
    !folder.join(pipeline::FILE).is_file()
}

/// Every output in profiles.yml, with the database that it leads to. `files` has the version that this is about.
pub fn targets(root: &Path, files: &Path, settings: &Settings) -> Result<Vec<Output>> {
    Project::outputs(root, files, settings, |site| lead(site, settings).map(|address| place(&address)))
}

fn lead(site: &Site, settings: &Settings) -> Result<Address> {
    let address = Project::postgres(site, settings)?;
    if address.host().contains(',') {
        bail!("There are several servers here. Gremlin has to know which one production is, so name one.");
    }
    Ok(address)
}

/// Finds a target by its name, and says which ones there are when that doesn't work.
pub fn pick(root: &Path, files: &Path, settings: &Settings, target: &str) -> Result<Address> {
    super::pick(&targets(root, files, settings)?, target)?;
    lead(&Site { root: root.into(), files: files.into(), target: Some(target.into()), home: None }, settings)
}

/// Every file that belongs to the version of the project in this folder: what dbt reads with these settings, also in the packages.
pub fn files(folder: &Path, settings: &Settings) -> Result<BTreeSet<PathBuf>> {
    let mut all = Project::read_by_dbt(folder, settings)?;
    all.extend(Project::read_in_packages(folder, settings)?);
    Ok(all)
}

/// The commit that these files are from. git doesn't know the packages, and package-lock.yml says which ones those are.
pub fn commit(root: &Path, code: &BTreeSet<PathBuf>, settings: &Settings) -> Option<String> {
    let packages = Project::packages(root, settings).ok()?;
    let own: Vec<PathBuf> = code.iter().filter(|file| !file.starts_with(&packages)).cloned().collect();
    let counts = |path: &str| [".sql", ".yml", ".yaml", ".csv", ".py"].iter().any(|end| path.ends_with(end));
    commit_of(root, root, &own, &counts)
}

/// What something is called in the project, and what that leads to: a model and its table, or a setting and a folder.
pub type Found = BTreeSet<(String, String)>;

/// How a version of the project goes about its work. Its files don't say all of that: it also comes from profiles.yml, from settings
/// and from dbt itself.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Ways {
    /// The version of dbt.
    dbt: String,
    schema: String,
    role: Option<String>,
    search_path: Option<String>,
    /// Where it takes its files from.
    folders: Found,
    /// The settings that it asks for, and that Gremlin keeps from dbt.
    hidden: Found,
    /// Every table and view that it makes.
    makes: Found,
    /// The raw tables that it starts from.
    reads: Found,
    /// The tests that it runs.
    checks: Found,
}

impl Ways {
    pub fn of(dbt: &Dbt, folders: Found, hidden: BTreeSet<String>) -> Self {
        let (mut makes, mut reads, mut checks) = (Found::new(), Found::new(), Found::new());
        for (id, name) in dbt.manifest.leads() {
            let kind = match id.split('.').next() {
                Some("source") => &mut reads,
                Some("test" | "unit_test") => &mut checks,
                _ => &mut makes,
            };
            kind.insert((id, name));
        }
        Self {
            dbt: dbt.manifest.written_by.clone(),
            schema: dbt.profile.schema.clone(),
            role: dbt.role().map(String::from),
            search_path: dbt.profile.search_path.clone(),
            folders,
            hidden: hidden.into_iter().map(|name| (name.clone(), name)).collect(),
            makes,
            reads,
            checks,
        }
    }

    /// Why the version of this release would now do something that nobody confirmed.
    pub fn unlike(&self, now: &Self, number: u64) -> Option<String> {
        let other = |what: &str, then: &str, now: &str| (then != now).then(|| format!("{what} {now} instead of {then}"));
        let who = |role: &Option<String>| role.clone().unwrap_or("whoever logs in".into());
        let place = |path: &Option<String>| path.clone().unwrap_or("the usual schemas".into());
        // Macros can also do something with the schema by themselves.
        let makes = differs("make", &self.makes, &now.makes).or_else(|| other("build in the schema", &self.schema, &now.schema));
        let reads = differs("read", &self.reads, &now.reads);
        let checks = differs("run the test", &self.checks, &now.checks);
        let role = other("work as", &who(&self.role), &who(&now.role));
        let path = other("look for tables in", &place(&self.search_path), &place(&now.search_path));
        let hidden = differs("do without", &self.hidden, &now.hidden);
        not_confirmed(&[makes, reads, checks, role, path, hidden], number)
    }

    /// What dbt doesn't know here, although the project asks for it.
    pub fn misses(&self) -> Option<String> {
        let names: Vec<&str> = self.hidden.iter().map(|(name, _)| name.as_str()).collect();
        (!names.is_empty()).then(|| {
            format!(
                "The project asks for {}, and dbt doesn't get to see that, because it leads to a database or has a password. \
                 So something can come out in another way than with \"dbt build\".",
                some(&names)
            )
        })
    }

    /// The same for the folders alone. Nobody has to wait for dbt to know that.
    pub fn elsewhere(&self, now: &Found, number: u64) -> Option<String> {
        not_confirmed(&[differs("take files from", &self.folders, now)], number)
    }

    /// Whether dbt itself is another one by now. It can do the same work in another way.
    pub fn other_dbt(&self, now: &Self, number: u64) -> Option<String> {
        (self.dbt != now.dbt).then(|| {
            format!("This is dbt {} now. Release {number} was made with {}, so something can come out in another way.", now.dbt, self.dbt)
        })
    }
}

/// What's different now, if anything is.
fn differs(what: &str, then: &Found, now: &Found) -> Option<String> {
    let only = |one: &Found, other: &Found| {
        let names: BTreeSet<&str> = one.difference(other).map(|(_, name)| name.as_str()).collect();
        (!names.is_empty()).then(|| some(&names.into_iter().collect::<Vec<_>>()))
    };
    match (only(now, then), only(then, now)) {
        (None, None) => None,
        (Some(new), None) => Some(format!("also {what} {new}")),
        (None, Some(old)) => Some(format!("no longer {what} {old}")),
        (Some(new), Some(old)) if new == old => Some(format!("{what} {new} for something else")),
        (Some(new), Some(old)) => Some(format!("{what} {new} instead of {old}")),
    }
}

fn not_confirmed(what: &[Option<String>], number: u64) -> Option<String> {
    let what: Vec<&str> = what.iter().flatten().map(String::as_str).collect();
    (!what.is_empty()).then(|| {
        format!(
            "This would now {}, because profiles.yml, an environment variable or dbt itself is different than in release {number}. \
             Deploy the project again, so you can see what that does.",
            what.join(" and ")
        )
    })
}

/// What's in the files of a project, except for those that are data, or only there to read.
fn texts(folder: &Path, code: &BTreeSet<PathBuf>) -> impl Iterator<Item = String> {
    let tells = |file: &&PathBuf| file.extension().is_none_or(|end| !["csv", "md", "json"].iter().any(|other| end == *other));
    code.iter().filter(tells).filter_map(|file| fs::read_to_string(folder.join(file)).ok())
}

/// The settings that the files of a project ask for by name.
pub fn asks(folder: &Path, code: &BTreeSet<PathBuf>) -> BTreeSet<String> {
    texts(folder, code).flat_map(|text| asked(&text)).collect()
}

/// Every table that the code of a project names together with its schema, in small letters. dbt itself only knows about what's in a
/// ref or a source. `schema` is the one of the target.
pub fn named(folder: &Path, code: &BTreeSet<PathBuf>, schema: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    texts(folder, code).for_each(|text| names_in(&text, schema, &mut found));
    found
}

fn names_in(text: &str, schema: &str, found: &mut BTreeSet<String>) {
    let text = text.to_lowercase().replace('"', "");
    let (mut plain, mut rest) = (String::with_capacity(text.len()), text.as_str());
    while let Some((before, after)) = rest.split_once("{{") {
        let (inside, after) = after.split_once("}}").unwrap_or((after, ""));
        plain.push_str(before);
        match inside.trim_matches(['-', ' ', '\n', '\t']) {
            "target.schema" | "schema" => plain.push_str(&schema.to_lowercase()),
            // There can be a name in here as well.
            _ => plain.extend([" ", inside, " "]),
        }
        rest = after;
    }
    plain.push_str(rest);
    for word in plain.split(|c: char| !(c.is_alphanumeric() || "_$.".contains(c))) {
        let parts: Vec<&str> = word.split('.').collect();
        found.extend(parts.windows(2).filter(|two| two.iter().all(|part| !part.is_empty())).map(|two| two.join(".")));
    }
}

/// What stays the way it is, although it looks like something of this project: it's in a schema that this builds in, or an earlier
/// version `made` it. Such as the table of a model that's gone, because dbt never cleans that up. `ours` does change.
pub fn others<'a>(dbt: &Dbt, there: impl Iterator<Item = &'a Name>, made: &BTreeSet<Name>, ours: &dyn Fn(&Name) -> bool) -> Vec<String> {
    let own = dbt.manifest.own();
    let schemas: BTreeSet<&str> = own.iter().map(|name| name.schema.as_str()).collect();
    let raw: BTreeSet<Name> = dbt.manifest.raw().into_iter().map(|(_, name)| name).collect();
    let near = |name: &Name| schemas.contains(name.schema.as_str()) || made.contains(name);
    let other = |name: &&Name| near(name) && !own.contains(*name) && !raw.contains(*name) && !ours(name);
    let mut all: Vec<String> = there.filter(other).map(Name::to_string).collect();
    all.sort();
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_tables_that_code_names_by_itself() {
        let names = |text: &str| {
            let mut found = BTreeSet::new();
            names_in(text, "Analytics", &mut found);
            found.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(names("select * from Raw.Orders o join \"legacy\".\"Prices\" p on true"), ["legacy.prices", "raw.orders"]);
        assert_eq!(names("insert into {{ target.schema }}.log select 1.5, now()"), ["1.5", "analytics.log"]);
        assert_eq!(
            names("{{- schema -}}.audit, {{ keep('ops.runs') }}, shop.raw.lines."),
            ["analytics.audit", "ops.runs", "raw.lines", "shop.raw"]
        );
        assert_eq!(names("select a . b, {{ ref('orders') }}.id, .5, x."), Vec::<String>::new());
    }

    #[test]
    fn a_version_only_does_again_what_someone_confirmed() {
        // The name of a table is also what makes it here, unless it says something else.
        let found = |all: &[&str]| {
            let pairs = all.iter().map(|text| text.split_once('=').unwrap_or((text.rsplit('.').next().unwrap(), text)));
            pairs.map(|(id, name)| (id.to_string(), name.to_string())).collect::<Found>()
        };
        let then = Ways { dbt: "1.12.8".into(), schema: "main".into(), makes: found(&["orders", "sales"]), ..Ways::default() };
        assert_eq!(then.unlike(&Ways { dbt: "1.13.0".into(), ..then.clone() }, 3), None);
        assert!(then.other_dbt(&then, 3).is_none());
        let why = |now: Ways| then.unlike(&now, 3).unwrap();
        assert!(
            why(Ways { makes: found(&["orders", "x.sales"]), schema: "x".into(), ..then.clone() })
                .contains("now make x.sales instead of sales, because")
        );
        assert!(why(Ways { makes: found(&["orders"]), ..then.clone() }).contains("no longer make sales"));
        assert!(why(Ways { schema: "x".into(), ..then.clone() }).contains("build in the schema x instead of main"));
        let other = Ways { reads: found(&["raw.b"]), checks: found(&["unique_b"]), ..then.clone() };
        assert!(why(other.clone()).contains("now also read raw.b and also run the test unique_b, because"));
        assert!(
            other
                .unlike(&Ways { reads: found(&["raw.c"]), ..then.clone() }, 3)
                .unwrap()
                .contains("read raw.c instead of raw.b and no longer")
        );
        // Two of them can trade places, and two tests can have the same name.
        let trade = |one: &[&str], other: &[&str]| {
            Ways { reads: found(one), ..then.clone() }.unlike(&Ways { reads: found(other), ..then.clone() }, 3)
        };
        assert!(trade(&["a=raw.a", "b=raw.b"], &["a=raw.b", "b=raw.a"]).unwrap().contains("now read raw.a, raw.b for something else"));
        assert!(trade(&["a=adds_up", "b=adds_up"], &["a=adds_up"]).unwrap().contains("no longer read adds_up"));
        let folders = Ways { folders: found(&["macro-paths=a"]), ..then.clone() };
        assert!(folders.elsewhere(&folders.folders, 3).is_none());
        assert!(
            folders.elsewhere(&found(&["macro-paths=b"]), 3).unwrap().starts_with("This would now take files from b instead of a, because")
        );
        assert!(then.misses().is_none());
        let hidden = Ways { hidden: found(&["COLOUR"]), ..then.clone() };
        assert!(hidden.misses().unwrap().starts_with("The project asks for COLOUR, and dbt doesn't get to see that, because"));
        assert!(why(hidden).contains("now also do without COLOUR, because"));
        let role = Ways { role: Some("owner".into()), search_path: Some("a, b".into()), ..then.clone() };
        assert!(why(role).contains("work as owner instead of whoever logs in and look for tables in a, b instead of the usual schemas"));
    }
}
