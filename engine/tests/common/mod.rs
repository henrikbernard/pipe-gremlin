//! Small real projects in temp folders.
// Not every test file uses all of this.
#![allow(dead_code)]

use std::{fs, path::Path};

use gremlin::{
    engine::Engine,
    floor::{Factory, NodeState, RunRequest, RunState},
};
use tempfile::TempDir;

pub fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "dbt_project.yml", "name: shop\nprofile: shop\n");
    write(dir.path(), "profiles.yml", "shop: {target: dev, outputs: {dev: {type: duckdb, path: shop.duckdb}}}\n");
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    dir
}

pub fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub fn run(engine: &Engine, request: RunRequest) -> RunState {
    engine.execute(engine.plan(&request).unwrap()).unwrap()
}

pub fn state(engine: &Engine, id: &str) -> NodeState {
    engine.states()[id].clone()
}

pub fn cells(engine: &Engine, id: &str) -> Vec<Vec<Option<String>>> {
    let mut rows = engine.rows(id, 100).unwrap().rows;
    rows.sort();
    rows
}
