//! The files of a pipeline on Postgres, while it's being released. The code is frozen. Everything else, such as data and
//! settings, is lent to someone's own code as it is now. dbt only gets the code.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use super::git;
use crate::{files::is_code, production::hex};

/// What's larger than this is only copied when that takes no time. Otherwise a step works with the real one.
const LARGE: u64 = 50 << 20;
/// The same for all copies together.
const TOTAL: u64 = 1 << 30;
const MANY: usize = 20_000;
/// A folder with more files than this is lent as a whole.
const TOO_MANY: usize = 200_000;
/// Nothing in here belongs to a project.
const NEVER: [&str; 3] = [".git", ".gremlin", "__pycache__"];
/// These are always lent as a whole.
const TOOLS: [&str; 4] = ["node_modules", "venv", "env", "site-packages"];

/// Whether a file has passwords in it, going by its name.
fn is_secret(path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    (name == ".env" || name.starts_with(".env.")) && ![".example", ".sample", ".template"].iter().any(|end| name.ends_with(end))
}

/// Whether a file says what a pipeline does, going by its name. Anything else can be data that comes and goes.
fn tells(path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let end = name.rsplit_once('.').map(|(_, end)| end.to_ascii_lowercase()).unwrap_or_default();
    is_code(path)
        || ["yml", "yaml", "toml", "cfg", "ini", "j2", "jinja"].contains(&end.as_str())
        || ["Makefile", "makefile", "GNUmakefile", "Dockerfile", "requirements.txt"].contains(&name.as_ref())
}

fn belongs(path: &Path) -> bool {
    !path.components().any(|part| NEVER.iter().any(|name| part.as_os_str() == *name)) && !is_secret(path)
}

/// Every file that's part of a version of the project, seen from its folder. In git, that's what git knows about, and code that
/// it doesn't know yet. Without git, it's all code. `own` are the files that the steps write themselves.
pub fn code(root: &Path, own: &BTreeSet<String>) -> Result<BTreeSet<PathBuf>> {
    let list = |args: &[&str]| -> Option<Vec<PathBuf>> {
        Some(git(root, args, "")?.split('\0').filter(|name| !name.is_empty()).map(PathBuf::from).collect())
    };
    let known = list(&["ls-files", "-z", "--cached"]);
    let found: Vec<PathBuf> = match known.filter(|known| !known.is_empty()) {
        Some(known) => {
            let new = list(&["ls-files", "-z", "--others", "--exclude-standard"]).unwrap_or_default();
            known.into_iter().chain(new.into_iter().filter(|path| tells(path))).collect()
        }
        None => {
            let tool = |path: &Path| {
                path.join("pyvenv.cfg").exists() || path.file_name().is_some_and(|name| TOOLS.iter().any(|tool| name == *tool))
            };
            let hidden = |name: &str| name.starts_with('.');
            let walk = WalkDir::new(root).into_iter().filter_entry(|entry| {
                entry.depth() == 0 || !(hidden(&entry.file_name().to_string_lossy()) || entry.file_type().is_dir() && tool(entry.path()))
            });
            let files = walk.flatten().filter(|entry| entry.file_type().is_file() && tells(entry.path()));
            files.filter_map(|entry| Some(entry.path().strip_prefix(root).ok()?.to_path_buf())).collect()
        }
    };
    let wanted = |path: &PathBuf| belongs(path) && !own.contains(path.to_string_lossy().as_ref()) && root.join(path).is_file();
    Ok(found.into_iter().filter(wanted).collect())
}

/// Every file in a folder where Gremlin keeps a version of a project.
pub fn kept(folder: &Path) -> BTreeSet<PathBuf> {
    let files = WalkDir::new(folder).into_iter().flatten().filter(|entry| entry.file_type().is_file());
    files.filter_map(|entry| Some(entry.path().strip_prefix(folder).ok()?.to_path_buf())).collect()
}

pub fn copy(root: &Path, files: &BTreeSet<PathBuf>, to: &Path) -> Result<()> {
    for file in files {
        let place = to.join(file);
        fs::create_dir_all(place.parent().unwrap_or(to))?;
        fs::copy(root.join(file), &place).with_context(|| format!("Can't copy {}", file.display()))?;
    }
    Ok(())
}

/// Stands for all of these, down to the last byte.
pub fn hash(root: &Path, files: &BTreeSet<PathBuf>) -> Result<String> {
    let mut all = Sha256::new();
    for file in files {
        let bytes = fs::read(root.join(file)).with_context(|| format!("Can't read {}", file.display()))?;
        // With the size of both, so nothing can move from one to the next.
        for part in [file.to_string_lossy().as_bytes(), &bytes] {
            all.update((part.len() as u64).to_le_bytes());
            all.update(part);
        }
    }
    Ok(hex(&all.finalize()))
}

/// How a file was at some moment, without reading it.
type Stamp = Option<(u64, Option<SystemTime>)>;

fn stamp(path: &Path) -> Stamp {
    let about = fs::symlink_metadata(path).ok().filter(|about| about.is_file())?;
    Some((about.len(), about.modified().ok()))
}

/// Makes a copy that takes no time or room, because both share what they have in common. Not every disk can do that.
fn share(from: &Path, to: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok((real, copy)) = fs::File::open(from).and_then(|real| Ok((real, fs::File::create_new(to)?))) else { return false };
        let done = rustix::fs::ioctl_ficlone(&copy, &real).is_ok();
        if !done {
            let _ = fs::remove_file(to);
        }
        done
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (from, to);
        false
    }
}

fn set_time(path: &Path, time: SystemTime) {
    let _ = fs::File::options().write(true).open(path).and_then(|file| file.set_modified(time));
}

/// Lets a path here lead to the real thing. Returns whether that's possible on this system.
fn lend_one(real: &Path, copy: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    std::os::unix::fs::symlink(real, copy)?;
    #[cfg(not(unix))]
    let _ = (real, copy);
    Ok(cfg!(unix))
}

/// A copy of a project where the steps can do what they want.
pub struct Bench {
    root: PathBuf,
    /// The code of this version, and the folder that it came from.
    code: (PathBuf, BTreeSet<PathBuf>),
    pub folder: PathBuf,
    /// Every file that was put here, and how it was then: here and in the project.
    there: BTreeMap<PathBuf, (Stamp, Stamp)>,
    /// What the steps left behind when they were done with the release itself.
    left: PathBuf,
    /// What they wrote, moved or threw away. Whether it's still there.
    pub changes: BTreeMap<PathBuf, bool>,
    /// Files that are too large to copy, so the steps got the real ones. How those were then.
    lent: BTreeMap<PathBuf, Stamp>,
    /// Folders with too many files to look at. Whatever happens in there happens in the project.
    pub open: Vec<String>,
    size: u64,
}

impl Bench {
    /// `from` has the code of this version, and `stays` is what the project has now that isn't a part of any version.
    pub fn new(root: &Path, from: &Path, code: &BTreeSet<PathBuf>, unreleased: &BTreeSet<PathBuf>, room: &Path) -> Result<Self> {
        // Links lead there from somewhere else.
        let mut bench = Self::alone(&root.canonicalize()?, from, code, room)?;
        let shared: BTreeSet<&Path> = code.iter().chain(unreleased).flat_map(|file| file.ancestors().skip(1)).collect();
        bench.lend(Path::new(""), &shared, unreleased)?;
        Ok(bench)
    }

    /// Only the code of this version. That's enough for dbt, because whatever it writes goes somewhere else.
    pub fn alone(root: &Path, from: &Path, code: &BTreeSet<PathBuf>, room: &Path) -> Result<Self> {
        let folder = room.join("project");
        match fs::remove_dir_all(&folder) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => fs::create_dir(&folder)?,
        }
        copy(from, code, &folder)?;
        let mut bench = Self {
            root: root.into(),
            code: (from.into(), code.clone()),
            folder,
            there: BTreeMap::new(),
            left: room.join("left"),
            changes: BTreeMap::new(),
            lent: BTreeMap::new(),
            open: Vec::new(),
            size: 0,
        };
        for file in code {
            bench.there.insert(file.clone(), (stamp(&bench.folder.join(file)), stamp(&root.join(file))));
        }
        Ok(bench)
    }

    /// Everything in this folder of the project that isn't code. `shared` are the folders that have code in them.
    fn lend(&mut self, folder: &Path, shared: &BTreeSet<&Path>, unreleased: &BTreeSet<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(self.root.join(folder))?.flatten() {
            let (name, own) = (entry.file_name(), folder.join(entry.file_name()));
            if NEVER.iter().any(|never| name == *never) || self.there.contains_key(&own) || unreleased.contains(&own) {
                continue;
            }
            let (real, copy, kind) = (entry.path(), self.folder.join(&own), entry.file_type()?);
            let hidden = name.to_string_lossy().starts_with('.');
            // A folder with code can also be a link, such as a package of dbt that's in the same project.
            if kind.is_dir() || (kind.is_symlink() && shared.contains(own.as_path())) {
                let whole = hidden || TOOLS.iter().any(|tool| name == *tool) || real.join("pyvenv.cfg").exists();
                let large = !whole && !shared.contains(own.as_path()) && self.is_large(&real);
                if shared.contains(own.as_path()) || !(whole || large) {
                    fs::create_dir_all(&copy)?;
                    self.lend(&own, shared, unreleased)?;
                    continue;
                }
                if large {
                    self.open.push(own.display().to_string());
                }
            } else if kind.is_file() && !hidden && !is_secret(&own) {
                let fits = self.fits(entry.metadata()?.len());
                if fits {
                    fs::copy(&real, &copy).with_context(|| format!("Can't copy {}", own.display()))?;
                }
                if fits || share(&real, &copy) {
                    if let Ok(time) = entry.metadata()?.modified() {
                        set_time(&copy, time);
                    }
                    self.there.insert(own, (stamp(&copy), stamp(&real)));
                    continue;
                }
                self.lent.insert(own.clone(), stamp(&real));
            }
            // The real thing, for whatever is too large, too secret or none of our business.
            if !lend_one(&real, &copy).with_context(|| format!("Can't lend {}", own.display()))? {
                // Nobody threw away what was never here.
                self.lent.remove(&own);
            }
        }
        Ok(())
    }

    fn fits(&mut self, size: u64) -> bool {
        let fits = size <= LARGE && self.size + size <= TOTAL && self.there.len() < MANY;
        if fits {
            self.size += size;
        }
        fits
    }

    fn is_large(&self, folder: &Path) -> bool {
        let files = WalkDir::new(folder).into_iter().flatten().filter(|entry| entry.file_type().is_file());
        self.there.len() + self.lent.len() + files.take(TOO_MANY + 1).count() > TOO_MANY
    }

    /// What's different here since it was put here.
    fn differences(&self) -> BTreeMap<PathBuf, bool> {
        let walk = WalkDir::new(&self.folder).into_iter().filter_entry(|entry| entry.file_name() != "__pycache__");
        let files = walk.flatten().filter(|entry| entry.file_type().is_file() && entry.path().extension().is_none_or(|end| end != "pyc"));
        let now: BTreeSet<PathBuf> = files.filter_map(|entry| Some(entry.path().strip_prefix(&self.folder).ok()?.to_path_buf())).collect();
        let other = |file: &&PathBuf| self.there.get(*file).is_none_or(|(then, _)| *then != stamp(&self.folder.join(file)));
        // Not everything that's still there is something to look at.
        let is_gone = |file: &&PathBuf| fs::symlink_metadata(self.folder.join(file)).is_err();
        let gone = self.there.keys().chain(self.lent.keys()).filter(is_gone).map(|file| (file.clone(), false));
        now.iter().filter(other).map(|file| (file.clone(), true)).chain(gone).collect()
    }

    /// The steps are done. What they left in the files goes to the project when the release goes out, and not before.
    pub fn settle(&mut self) -> Result<()> {
        self.changes = self.differences();
        let there: BTreeSet<PathBuf> = self.changes.iter().filter(|(_, there)| **there).map(|(file, _)| file.clone()).collect();
        copy(&self.folder, &there, &self.left)
    }

    /// Puts everything here back to how it was when the steps were done, whatever the gremlin did after that.
    pub fn restore(&self) -> Result<()> {
        for (file, there) in self.differences() {
            let place = self.folder.join(&file);
            // The folder can be gone as well.
            fs::create_dir_all(place.parent().unwrap_or(&self.folder))?;
            match self.changes.get(&file) {
                Some(true) => drop(fs::copy(self.left.join(&file), &place)?),
                Some(false) if there => fs::remove_file(&place)?,
                Some(false) => {}
                None if self.lent.contains_key(&file) => {
                    if there {
                        fs::remove_file(&place)?;
                    }
                    lend_one(&self.root.join(&file), &place)?;
                }
                None if there && !self.there.contains_key(&file) => fs::remove_file(&place)?,
                None => {
                    let (from, code) = &self.code;
                    let from = if code.contains(&file) { from } else { &self.root };
                    // Someone can have thrown it away in the project meanwhile.
                    match fs::copy(from.join(&file), &place) {
                        Err(error) if error.kind() == ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                        // It's what it was, so it has to look like that as well.
                        Ok(_) => {
                            if let Some((Some((_, Some(time))), _)) = self.there.get(&file) {
                                set_time(&place, *time);
                            }
                        }
                    }
                }
            }
        }
        let missing = self.changes.iter().filter(|(file, there)| **there && !self.folder.join(file).exists());
        let missing = missing.map(|(file, _)| file.clone()).collect();
        copy(&self.left, &missing, &self.folder)
    }

    /// Does the same in the project itself. A file that someone else changed meanwhile stays the way it is now. Returns those.
    pub fn bring_back(&self) -> Vec<String> {
        let mut left = Vec::new();
        for (file, there) in &self.changes {
            let place = self.root.join(file);
            let then = self.there.get(file).map(|(_, then)| *then).or(self.lent.get(file).copied()).flatten();
            // Whatever a link leads to belongs to someone else.
            let done = if stamp(&place) != then || place.is_symlink() {
                false
            } else if *there {
                let folder = place.parent().map_or(Ok(()), fs::create_dir_all);
                folder.and_then(|()| fs::copy(self.left.join(file), &place)).is_ok()
            } else {
                fs::remove_file(&place).is_ok()
            };
            if !done {
                left.push(file.to_string_lossy().into_owned());
            }
        }
        left
    }

    /// The files that are too large to copy, for as far as someone wrote in them since then.
    pub fn spoiled(&self) -> Vec<String> {
        let other = self.lent.iter().filter(|(file, then)| stamp(&self.root.join(file)) != **then);
        other.map(|(file, _)| file.to_string_lossy().into_owned()).collect()
    }

    /// The files that the steps write themselves, so they're no part of a version.
    pub fn written(&self) -> BTreeSet<String> {
        self.changes.keys().map(|file| file.to_string_lossy().into_owned()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_file_is_only_lent_when_it_has_to_be() {
        let (root, room) = (tempfile::tempdir().unwrap(), tempfile::tempdir_in(".").unwrap());
        for (root, name) in [(root.path(), "in memory, perhaps"), (&room.path().join("root"), "on the same disk")] {
            fs::create_dir_all(root).unwrap();
            let real = root.join("big.csv");
            fs::File::create(&real).unwrap().set_len(LARGE + 1).unwrap();
            let rest = room.path().join(name);
            fs::create_dir(&rest).unwrap();
            let bench = Bench::new(root, root, &BTreeSet::new(), &BTreeSet::new(), &rest).unwrap();
            assert!(bench.spoiled().is_empty());
            fs::File::options().write(true).open(bench.folder.join("big.csv")).unwrap().set_len(3).unwrap();
            // Either nothing happened to the real one, or Gremlin knows.
            let same = fs::metadata(&real).unwrap().len() == LARGE + 1;
            assert_eq!(bench.spoiled(), if same { Vec::new() } else { vec!["big.csv".to_string()] });
            println!("{name}: {}", if same { "copied" } else { "lent" });
        }
    }

    #[test]
    fn nothing_real_goes_away_by_itself() {
        let (root, room) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for name in ["raw/big.csv", "raw/small.csv", "code.pyc"] {
            fs::create_dir_all(root.path().join("raw")).unwrap();
            fs::write(root.path().join(name), "real").unwrap();
        }
        fs::File::options().write(true).open(root.path().join("raw/big.csv")).unwrap().set_len(LARGE + 1).unwrap();
        let mut bench = Bench::new(root.path(), root.path(), &BTreeSet::new(), &BTreeSet::new(), room.path()).unwrap();
        // As if this disk can't share it.
        let big = PathBuf::from("raw/big.csv");
        if bench.there.remove(&big).is_some() {
            fs::remove_file(bench.folder.join(&big)).unwrap();
            lend_one(&root.path().join(&big), &bench.folder.join(&big)).unwrap();
            bench.lent.insert(big.clone(), stamp(&root.path().join(&big)));
        }
        assert!(bench.differences().is_empty(), "{:?}", bench.differences());
        fs::remove_dir_all(bench.folder.join("raw")).unwrap();
        assert!(root.path().join("raw/big.csv").exists() && root.path().join("raw/small.csv").exists());
        // Then it's what it was, also for whoever looks at the time.
        bench.restore().unwrap();
        assert!(bench.differences().is_empty(), "{:?}", bench.differences());

        fs::remove_file(bench.folder.join("raw/big.csv")).unwrap();
        fs::write(bench.folder.join("out.csv"), "new").unwrap();
        bench.settle().unwrap();
        assert_eq!(bench.changes, BTreeMap::from([(big, false), ("out.csv".into(), true)]));
        // Meanwhile, someone lets that name lead to something else.
        fs::write(room.path().join("else.csv"), "theirs").unwrap();
        lend_one(&room.path().join("else.csv"), &root.path().join("out.csv")).unwrap();
        assert_eq!(bench.bring_back(), ["out.csv"]);
        assert_eq!(fs::read_to_string(room.path().join("else.csv")).unwrap(), "theirs");
        assert!(!root.path().join("raw/big.csv").exists() && root.path().join("code.pyc").exists());
    }

    #[test]
    #[cfg(unix)]
    fn code_behind_a_link_is_copied_like_the_rest() {
        let (root, room) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (real, seen) = ("shared/macros/twice.sql", "dbt_packages/shared/macros/twice.sql");
        fs::create_dir_all(root.path().join("shared/macros")).unwrap();
        fs::create_dir(root.path().join("dbt_packages")).unwrap();
        fs::write(root.path().join(real), "old").unwrap();
        std::os::unix::fs::symlink("../shared", root.path().join("dbt_packages/shared")).unwrap();
        let code = [real, seen].map(PathBuf::from).into();
        let bench = Bench::new(root.path(), root.path(), &code, &BTreeSet::new(), room.path()).unwrap();
        fs::write(bench.folder.join(seen), "new").unwrap();
        let read = |folder: &Path, name: &str| fs::read_to_string(folder.join(name)).unwrap();
        assert_eq!([read(root.path(), real), read(&bench.folder, real), read(&bench.folder, seen)], ["old", "old", "new"]);
    }

    #[test]
    fn what_the_steps_did_with_files_comes_back_after_the_attacks() {
        let (root, room) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for name in ["gone.txt", "kept.txt", "other.txt"] {
            fs::write(root.path().join(name), "old").unwrap();
        }
        let mut bench = Bench::new(root.path(), root.path(), &BTreeSet::new(), &BTreeSet::new(), room.path()).unwrap();
        let at = |name: &str| bench.folder.join(name);
        let (gone, kept, other, new) = (at("gone.txt"), at("kept.txt"), at("other.txt"), at("new.txt"));
        fs::remove_file(&gone).unwrap();
        fs::write(&new, "made by a step").unwrap();
        bench.settle().unwrap();
        // An attack does more of the same.
        fs::write(&kept, "attacked").unwrap();
        fs::remove_file(&other).unwrap();
        fs::remove_file(&new).unwrap();
        bench.restore().unwrap();
        let read = |path: &Path| fs::read_to_string(path).unwrap_or_default();
        assert_eq!([read(&gone), read(&kept), read(&other), read(&new)], ["", "old", "old", "made by a step"]);
        fs::write(&gone, "back").unwrap();
        bench.restore().unwrap();
        assert!(!gone.exists());
        assert_eq!(bench.bring_back(), Vec::<String>::new());
        assert!(!root.path().join("gone.txt").exists() && root.path().join("new.txt").exists());
    }
}
