//! What someone sees who just downloaded Gremlin and has no project yet.
#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Command, Stdio},
};

fn gremlin(folder: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gremlin"));
    command.args(args).current_dir(folder);
    command
}

/// Opens the world, closes it as soon as there's a link, and gives back what it said.
fn opened(folder: &Path, args: &[&str]) -> String {
    let mut child = gremlin(folder, args).args(["--no-browser", "--port", "0"]).stdout(Stdio::piped()).spawn().unwrap();
    let (mut said, mut lines) = (String::new(), BufReader::new(child.stdout.take().unwrap()));
    while !said.contains("/#key=") {
        assert!(lines.read_line(&mut said).unwrap() > 0, "It ended before there was a link: {said}");
    }
    // Once it answers, it also listens when someone wants to close it.
    let address = said.split("http://").nth(1).unwrap().split('/').next().unwrap();
    let mut line = TcpStream::connect(address).unwrap();
    write!(line, "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n").unwrap();
    let mut answer = String::new();
    line.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 "), "{answer}");
    assert!(Command::new("kill").arg(child.id().to_string()).status().unwrap().success());
    lines.read_to_string(&mut said).unwrap();
    assert!(child.wait().unwrap().success());
    said
}

#[test]
fn the_example_can_be_opened_broken_and_fixed() {
    let dir = tempfile::tempdir().unwrap();
    let said = opened(dir.path(), &["example"]);
    assert!(said.starts_with("The example is in ") && said.contains("harbour_bikes is open at"), "{said}");

    let run = || gremlin(dir.path(), &["run", "harbour-bikes"]).output().unwrap();
    let broken = run();
    let text = String::from_utf8_lossy(&broken.stdout);
    assert!(broken.status.code() == Some(1) && text.contains("found 51 bad rows"), "{text}");
    // What README.md says that you should do.
    let project = dir.path().join("harbour-bikes");
    let advice = fs::read_to_string(project.join("README.md")).unwrap();
    let missing = advice.lines().find(|line| line.starts_with("ST-25,")).unwrap();
    let stations = project.join("seeds/stations.csv");
    fs::write(&stations, fs::read_to_string(&stations).unwrap() + missing + "\n").unwrap();
    let fixed = run();
    assert!(fixed.status.success(), "{}", String::from_utf8_lossy(&fixed.stdout));

    let again = opened(dir.path(), &["example"]);
    assert!(again.contains("this is how you left it") && fs::read_to_string(&stations).unwrap().contains(missing), "{again}");
}

#[test]
fn a_folder_without_a_project_stays_clean() {
    let dir = tempfile::tempdir().unwrap();
    for command in ["open", "run", "try", "fix", "attack", "deploy", "undo", "refresh", "releases"] {
        let output = gremlin(dir.path(), &[command]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.code() == Some(2) && text.contains("there's no project here"), "{command}: {text}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "{command} left something behind");
    }
}
