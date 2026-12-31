//! How a terminal gets something done when the world is open. Only one Gremlin at a time can have the workshop, so the terminal leaves
//! a note in `.gremlin`, and the one that has it does the work and leaves the answer there. A coding agent can often write in the
//! project but not use the network. And this way nobody else needs the key of the world, which opens a lot more.
//!
//! Whoever can write in the project can leave a note. So a note can only ask for what changes nothing: to try a change, to find out
//! where a problem starts, or to try what the gremlin would do about it. Putting that in a file isn't among them: a terminal can do
//! that itself.

use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    engine::Engine,
    floor::{Occupied, Stopped},
    idea::{self, About, Ideas, Kind},
    production::hex,
    rig::{self, Rig, Wish},
    trail::Trail,
    warehouse::{Warehouse, lock},
};

/// How often both sides look.
const PAUSE: Duration = Duration::from_millis(250);
/// When nothing has happened to a note for this long, nothing will. It can also be a run in another terminal that has the workshop.
const PATIENCE: Duration = Duration::from_secs(10);
/// How often whoever picked it up shows that it's still at work.
const SIGN: Duration = Duration::from_secs(2);
/// How long an answer stays for someone who doesn't come back for it. It can have real data in it.
const KEEP: Duration = Duration::from_secs(600);
/// How many it works on at the same time.
const HANDS: usize = 4;
const LONGEST: u64 = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Ask {
    Try(Wish),
    /// The name of a machine or a check. Without one, it's about the first thing that's wrong.
    Trail(Option<String>),
    /// The same, for what the gremlin would do about it. With a kind, it only tries that one.
    Ideas(Option<String>, Option<Kind>),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Try(Box<rig::State>),
    Trail(Option<Box<Trail>>),
    Ideas(Box<idea::State>),
    /// Why it didn't work.
    No(String),
}

/// How far a note is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Ask,
    /// Someone is working on it.
    Work,
    Answer,
}

impl Stage {
    const ALL: [Self; 3] = [Self::Ask, Self::Work, Self::Answer];

    fn name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Work => "work",
            Self::Answer => "answer",
        }
    }

    fn file(self, folder: &Path, id: &str) -> PathBuf {
        folder.join(format!("{}-{id}.json", self.name()))
    }
}

/// Writes a note that only this user can read, in one go. Without room for it, nothing of it is left.
fn leave(path: &Path, note: &impl Serialize) -> Result<()> {
    let fresh = path.with_extension("new");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let write = || Ok(options.open(&fresh)?.write_all(&serde_json::to_vec(note)?).and_then(|()| fs::rename(&fresh, path))?);
    write().inspect_err(|_| drop(fs::remove_file(&fresh)))
}

/// Opens a note, unless it's a link to another file.
fn open(path: &Path, options: &mut fs::OpenOptions) -> std::io::Result<fs::File> {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    options.open(path)
}

fn read<T: DeserializeOwned>(path: &Path, limit: u64) -> Result<T> {
    let file = open(path, fs::OpenOptions::new().read(true))?;
    let about = file.metadata()?;
    anyhow::ensure!(about.is_file() && about.len() <= limit, "That's no note");
    let mut text = Vec::new();
    file.take(limit).read_to_end(&mut text)?;
    Ok(serde_json::from_slice(&text)?)
}

/// Where the Gremlin that has the workshop finds its notes.
pub struct Desk {
    folder: PathBuf,
}

impl Desk {
    /// Whatever is there already doesn't count. It can have come along with the project.
    pub fn open(root: &Path) -> Self {
        let desk = Self { folder: root.join(".gremlin") };
        desk.notes().iter().for_each(|(_, _, path)| drop(fs::remove_file(path)));
        desk
    }

    fn notes(&self) -> Vec<(Stage, String, PathBuf)> {
        let entries = fs::read_dir(&self.folder).into_iter().flatten().flatten();
        let note = |entry: fs::DirEntry| {
            let name = entry.file_name().into_string().ok()?;
            let (stage, id) = name.strip_suffix(".json").or(name.strip_suffix(".new"))?.split_once('-')?;
            let stage = Stage::ALL.into_iter().find(|other| other.name() == stage)?;
            let is_id = id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            is_id.then(|| (stage, id.to_string(), entry.path()))
        };
        entries.filter_map(note).collect()
    }

    /// The notes that nobody has picked up yet. What isn't a note isn't answered.
    fn next(&self) -> Vec<(String, Ask)> {
        let mut asked = Vec::new();
        for (stage, id, path) in self.notes() {
            if stage != Stage::Ask {
                let is_old =
                    path.symlink_metadata().and_then(|about| about.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEEP));
                if stage == Stage::Answer && is_old {
                    let _ = fs::remove_file(path);
                }
                continue;
            }
            let work = Stage::Work.file(&self.folder, &id);
            if path.extension().is_none_or(|kind| kind != "json") || fs::rename(&path, &work).is_err() {
                continue;
            }
            match read(&work, LONGEST) {
                Ok(ask) => asked.push((id, ask)),
                Err(_) => self.reply(
                    &id,
                    &Answer::No("Gremlin doesn't understand that. Is it another version than the one that has this open?".into()),
                ),
            }
        }
        asked
    }

    fn reply(&self, id: &str, answer: &Answer) {
        let place = Stage::Answer.file(&self.folder, id);
        if let Err(why) = leave(&place, answer) {
            eprintln!("Can't answer a terminal: {why:#}");
            // There may still be room for less than that.
            let _ = leave(&place, &Answer::No(format!("The answer doesn't fit in .gremlin. {why:#}")));
        }
        let _ = fs::remove_file(Stage::Work.file(&self.folder, id));
    }

    /// Shows that someone is still working on a note.
    fn show(&self, id: &str) {
        let work = open(&Stage::Work.file(&self.folder, id), fs::OpenOptions::new().write(true));
        let _ = work.and_then(|file| file.set_modified(SystemTime::now()));
    }

    /// Picks up notes for as long as this program runs.
    pub fn tend(self, rig: Arc<Rig>, ideas: Arc<Ideas>) {
        let (desk, busy) = (Arc::new(self), Arc::new(Mutex::new(BTreeSet::new())));
        thread::spawn(move || {
            let mut shown = Instant::now();
            loop {
                thread::sleep(PAUSE);
                if shown.elapsed() > SIGN {
                    shown = Instant::now();
                    lock(&busy).iter().for_each(|id: &String| desk.show(id));
                }
                for (id, ask) in desk.next() {
                    if lock(&busy).len() >= HANDS {
                        desk.reply(&id, &Answer::No("Gremlin is busy. Try again in a moment.".into()));
                        continue;
                    }
                    lock(&busy).insert(id.clone());
                    let (desk, busy, rig, ideas) = (desk.clone(), busy.clone(), rig.clone(), ideas.clone());
                    thread::spawn(move || {
                        // Whoever asked gets an answer, also when this ends with a bug.
                        let work = || does(&rig, &ideas, ask);
                        let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
                        desk.reply(&id, &answer.unwrap_or_else(|_| Answer::No("Gremlin hit a bug while doing this.".into())));
                        lock(&busy).remove(&id);
                    });
                }
            }
        });
    }
}

fn does(rig: &Rig, ideas: &Ideas, ask: Ask) -> Answer {
    let done = match ask {
        Ask::Try(wish) => rig.start().and_then(|shift| rig.work(shift, &wish)).map(|state| Answer::Try(Box::new(state))),
        Ask::Trail(name) => ideas.follow(name.as_deref()).map(|trail| Answer::Trail(trail.map(Box::new))),
        Ask::Ideas(name, only) => {
            rig.start().and_then(|shift| ideas.think(shift, &About::Trail(name), only)).map(|state| Answer::Ideas(Box::new(state)))
        }
    };
    done.unwrap_or_else(|why| Answer::No(if why.is::<Stopped>() { "Someone stopped it.".into() } else { format!("{why:#}") }))
}

/// A note that someone in a terminal waits for. Nothing of it is left when this is gone.
struct Note {
    folder: PathBuf,
    id: String,
}

impl Note {
    fn new(folder: &Path, ask: &Ask) -> Result<Self> {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("No random numbers: {e}"))?;
        let note = Self { folder: folder.into(), id: hex(&bytes) };
        let place = note.file(Stage::Ask);
        // A world that opens right now throws away whatever is there, also what's only half written.
        leave(&place, ask).or_else(|_| leave(&place, ask)).context("Can't ask the Gremlin that has this project open")?;
        Ok(note)
    }

    fn file(&self, stage: Stage) -> PathBuf {
        stage.file(&self.folder, &self.id)
    }

    /// How far it is, and when someone last did something with it. Nothing when it's gone.
    fn sign(&self) -> Option<(Stage, Option<SystemTime>)> {
        let sign = |stage| Some((stage, self.file(stage).symlink_metadata().ok()?.modified().ok()));
        // In this order, because someone can pick it up right now.
        sign(Stage::Ask).or_else(|| sign(Stage::Work))
    }

    fn answer(&self) -> Result<Option<Answer>> {
        let place = self.file(Stage::Answer);
        if place.symlink_metadata().is_err() {
            return Ok(None);
        }
        read(&place, u64::MAX).context("Can't read what the other Gremlin said").map(Some)
    }

    /// Takes it back. Not when someone picked it up just now.
    fn withdraw(&self) -> bool {
        fs::remove_file(self.file(Stage::Ask)).is_ok()
    }
}

impl Drop for Note {
    fn drop(&mut self) {
        for stage in Stage::ALL {
            let _ = fs::remove_file(self.file(stage));
        }
    }
}

/// How someone in a terminal gets something done.
pub enum Reached {
    /// By themselves, because nobody else has the project open.
    Open(Box<Engine>),
    Told(Answer),
}

/// Opens a project, or asks whoever has it open. Calls `waits` once when that one is working on it, also when it's done so soon that
/// nobody saw it at work.
pub fn reach(folder: &Path, ask: &Ask, mut waits: impl FnMut()) -> Result<Reached> {
    let occupied = match Engine::open(folder) {
        Ok(engine) => return Ok(Reached::Open(Box::new(engine))),
        Err(why) if why.is::<Occupied>() => why,
        Err(why) => return Err(why),
    };
    let root = folder.canonicalize()?;
    let mut note = Note::new(&root.join(".gremlin"), ask)?;
    let (mut looked, mut since, mut last) = (Instant::now(), Instant::now(), note.sign());
    let (mut seen, mut asked_twice) = (false, false);
    loop {
        thread::sleep(PAUSE);
        // In this order, because the answer comes before the rest goes.
        let sign = note.sign();
        if let Some(answer) = note.answer()? {
            if !seen {
                waits();
            }
            return Ok(Reached::Told(answer));
        }
        if sign != last {
            (last, since) = (sign, Instant::now());
        }
        match sign {
            Some((Stage::Work, _)) if !seen => {
                seen = true;
                waits();
            }
            // Someone opened the world just now, and that one starts with an empty desk. That doesn't happen twice.
            None if asked_twice => bail!("The Gremlin that has this project open doesn't answer. Its own terminal may say why."),
            None => {
                asked_twice = true;
                note = Note::new(&root.join(".gremlin"), ask)?;
            }
            _ => {}
        }
        // Whoever had it open can be gone by now.
        if looked.elapsed() > Duration::from_secs(1) {
            looked = Instant::now();
            if Warehouse::open(&root).is_ok() {
                match Engine::open(folder) {
                    // The answer can be the last thing that it did.
                    Ok(engine) => return Ok(note.answer()?.map_or_else(|| Reached::Open(Box::new(engine)), Reached::Told)),
                    Err(why) if why.is::<Occupied>() => {}
                    Err(why) => return Err(why),
                }
            }
        }
        // Nobody wants it, or whoever did is gone, and something else has the project open.
        if since.elapsed() > PATIENCE && (sign.is_some_and(|(stage, _)| stage == Stage::Work) || note.withdraw()) {
            return Err(occupied);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_real_note_counts() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(".gremlin");
        fs::create_dir(&folder).unwrap();
        let note = |name: &str, text: &str| fs::write(folder.join(name), text).unwrap();
        let there = || {
            let mut names: Vec<String> = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        };
        // These came with the project.
        note("ask-0000000000000001.json", r#"{"trail":null}"#);
        note("answer-0000000000000002.json", r#"{"no":"x"}"#);
        note("notes.json", "{}");
        let desk = Desk::open(dir.path());
        assert_eq!(there(), ["notes.json"]);
        assert!(desk.next().is_empty());

        let ask = Ask::Try(Wish { full_refresh: true });
        let mine = Note::new(&folder, &ask).unwrap();
        assert!(mine.sign().is_some_and(|(stage, _)| stage == Stage::Ask));
        assert_eq!(desk.next(), [(mine.id.clone(), ask.clone())]);
        let taken = mine.sign().unwrap();
        assert!(taken.0 == Stage::Work && mine.answer().unwrap().is_none() && !mine.withdraw());
        assert!(desk.next().is_empty());
        thread::sleep(Duration::from_millis(20));
        desk.show(&mine.id);
        assert!(mine.sign().is_some_and(|(stage, at)| stage == Stage::Work && at > taken.1));
        desk.reply(&mine.id, &Answer::No("Not now.".into()));
        assert!(matches!(mine.answer().unwrap(), Some(Answer::No(why)) if why == "Not now."));
        assert!(mine.sign().is_none());
        drop(mine);
        let mine = Note::new(&folder, &ask).unwrap();
        assert!(mine.withdraw() && desk.next().is_empty() && mine.sign().is_none());
        assert_eq!(there(), ["notes.json"]);

        // Something else than what a note can ask for, too much of it, a name that isn't one, and a link to another file.
        note("ask-0000000000000003.json", r#"{"run":{}}"#);
        note("ask-0000000000000007.json", r#"{"keep":{"id":"x"}}"#);
        note("ask-0000000000000004.json", &format!(r#"{{"trail":"{}"}}"#, "x".repeat(5000)));
        note("ask-..%2f..%2fetc.json", r#"{"trail":null}"#);
        note("ask-0000000000000005.new", r#"{"trail":null}"#);
        fs::write(dir.path().join("private"), r#"{"trail":null}"#).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("private"), folder.join("ask-0000000000000006.json")).unwrap();
        assert!(desk.next().is_empty());
        let refused: Answer = read(&folder.join("answer-0000000000000003.json"), u64::MAX).unwrap();
        assert!(matches!(refused, Answer::No(why) if why.contains("doesn't understand")));
        assert!(dir.path().join("private").exists());
    }
}
