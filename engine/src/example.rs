//! The example from this repository, for everyone who only has the program.

use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    path::Path,
};

use anyhow::{Context, Result, bail};

use crate::project::Project;

const NAME: &str = "harbour_bikes";

macro_rules! files {
    ($($path:literal,)*) => { &[$(($path, include_str!(concat!("../../examples/harbour-bikes/", $path)))),*] };
}

/// Everything that's in it. The file that makes it a project comes last, so half an example never looks like a whole one.
const FILES: &[(&str, &str)] = files![
    "README.md",
    "profiles.yml",
    "macros/minutes_between.sql",
    "models/schema.yml",
    "models/sources.yml",
    "models/marts/bikes_due_for_service.sql",
    "models/marts/daily_trips.sql",
    "models/marts/station_balance.sql",
    "models/marts/station_visits.sql",
    "models/marts/trip_history.sql",
    "models/staging/stg_bikes.sql",
    "models/staging/stg_trips.sql",
    "raw/bikes.csv",
    "raw/trips.csv",
    "seeds/stations.csv",
    "seeds/weather.csv",
    "tests/generic/not_negative.sql",
    "tests/no_trips_without_weather.sql",
    "dbt_project.yml",
];

/// Puts the example in this folder. Returns false when it's already there, and then it stays the way someone left it.
pub fn unpack(folder: &Path) -> Result<bool> {
    let trouble = || format!("Can't put the example in {}", folder.display());
    match fs::read_dir(folder) {
        Ok(mut inside) => {
            if inside.next().transpose().with_context(trouble)?.is_some() {
                if Project::name(folder).is_ok_and(|name| name == NAME) {
                    return Ok(false);
                }
                bail!("{} already has something else in it. Name a new folder for the example: gremlin example <folder>", folder.display());
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(trouble),
    }
    for (path, text) in FILES {
        let path = folder.join(path);
        // Never writes over anything, also not when someone else is just putting something there.
        let write = || File::create_new(&path)?.write_all(text.as_bytes());
        fs::create_dir_all(path.parent().unwrap_or(folder)).and_then(|()| write()).with_context(trouble)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use walkdir::WalkDir;

    use super::*;

    fn files(folder: &Path) -> Vec<(String, String)> {
        // What Gremlin and dbt leave behind isn't in git either.
        let left = |name: &str| name == ".gremlin" || name == "target" || name == "logs" || name.contains(".duckdb");
        let all = WalkDir::new(folder).into_iter().filter_entry(|entry| !entry.file_name().to_str().is_some_and(left)).map(Result::unwrap);
        let all = all.filter(|entry| entry.file_type().is_file());
        let mut all: Vec<_> = all
            .map(|entry| {
                let path = entry.path().strip_prefix(folder).unwrap().to_string_lossy().replace('\\', "/");
                (path, fs::read_to_string(entry.path()).unwrap())
            })
            .collect();
        all.sort();
        all
    }

    #[test]
    fn has_every_file_of_the_example() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("some/where");
        assert!(unpack(&folder).unwrap());
        assert_eq!(files(&folder), files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/harbour-bikes")));
        assert_eq!(Project::name(&folder).unwrap(), NAME);
    }

    #[test]
    fn leaves_everything_that_is_there_alone() {
        let dir = tempfile::tempdir().unwrap();
        assert!(unpack(dir.path()).unwrap(), "An empty folder is fine");
        let stations = dir.path().join("seeds/stations.csv");
        fs::write(&stations, "mine").unwrap();
        assert!(!unpack(dir.path()).unwrap());
        assert_eq!(fs::read_to_string(&stations).unwrap(), "mine");

        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("dbt_project.yml"), "name: shop\n").unwrap();
        let refused = unpack(other.path()).unwrap_err().to_string();
        assert!(refused.contains("already has something else in it"), "{refused}");
        // Half an example, because the disk was full for example.
        let half = tempfile::tempdir().unwrap();
        fs::write(half.path().join("README.md"), FILES[0].1).unwrap();
        assert!(unpack(half.path()).is_err());
        assert_eq!((files(other.path()).len(), files(half.path()).len()), (1, 1));
        let refused = format!("{:#}", unpack(&half.path().join("README.md")).unwrap_err());
        assert!(refused.contains("Can't put the example in"), "{refused}");
    }
}
