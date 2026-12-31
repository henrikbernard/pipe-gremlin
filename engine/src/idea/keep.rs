//! Puts the lines of an idea in a file, and takes them out again. Both only when nobody edited that file in the meantime. This is the
//! only code in Gremlin that changes a project, and it only does that when someone asks for it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Kind;
use crate::{
    floor::now,
    production::hex,
    project::Project,
    release::new_id,
    warehouse::{own_folder, refuse_link},
};

/// The list of what's in the files of the project now because of Gremlin.
const KEPT: &str = "kept.json";
/// How many of those it remembers.
const MANY: usize = 50;

/// Some lines for one file, and where they go in there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patch {
    /// Seen from the project.
    pub file: String,
    /// In bytes.
    pub at: usize,
    pub text: String,
    /// Stands for what's in that file without them. Nothing when there's no such file.
    pub was: Option<String>,
}

/// Lines of Gremlin that someone put in a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub id: String,
    pub kind: Kind,
    /// The machine that they change, and what they do to it.
    pub node: String,
    pub name: String,
    pub what: String,
    #[serde(flatten)]
    pub patch: Patch,
    /// Stands for what's in that file with them.
    is: String,
    /// How many of the folders that it's in are new as well.
    made_folders: usize,
    /// In seconds since 1970.
    pub when: u64,
    /// Whether nobody edited the file since then. Only then can Gremlin take them out again.
    #[serde(default)]
    pub stands: bool,
}

/// Stands for these bytes.
pub(super) fn stamp(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The same for a file. Nothing when it isn't there.
fn stamp_of(path: &Path) -> Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(stamp(&bytes))),
        Err(why) if why.kind() == ErrorKind::NotFound => Ok(None),
        Err(why) => Err(why).with_context(|| format!("Can't read {}", path.display())),
    }
}

/// Stands for every file of a project apart from this one, down to the last byte.
pub(crate) fn others(root: &Path, but: &str) -> Result<String> {
    let mut all = Sha256::new();
    for file in Project::files(root)?.into_iter().filter(|file| file != Path::new(but)) {
        let bytes = fs::read(root.join(&file))?;
        // With the size of both, so nothing can move from one to the next.
        for part in [file.to_string_lossy().as_bytes(), &bytes] {
            all.update((part.len() as u64).to_le_bytes());
            all.update(part);
        }
    }
    Ok(hex(&all.finalize()))
}

impl Patch {
    /// What the file is with these lines. Not when it's another one than they were made for.
    pub(super) fn with(&self, file: Option<&[u8]>) -> Result<Vec<u8>> {
        let is_same = file.map(stamp) == self.was;
        ensure!(is_same, "{} has changed since I looked at it, so I leave it alone.", self.file);
        let file = file.unwrap_or_default();
        let (before, after) = file.split_at_checked(self.at).with_context(|| format!("{} is too short for that", self.file))?;
        Ok([before, self.text.as_bytes(), after].concat())
    }

    /// Puts them in a copy of the project.
    pub(crate) fn put(&self, copy: &Path) -> Result<()> {
        let path = copy.join(&self.file);
        let file = fs::read(&path).ok();
        fs::create_dir_all(path.parent().unwrap_or(copy))?;
        Ok(fs::write(&path, self.with(file.as_deref())?)?)
    }

    /// Whether they're in the file, right where they belong. The rest of it can be different.
    pub(crate) fn is_in(&self, root: &Path) -> bool {
        let there = Files::of(root).and_then(|files| files.read(&self.file)).ok().and_then(|(_, there)| there);
        there.is_some_and(|there| there.get(self.at..self.at + self.text.len()) == Some(self.text.as_bytes()))
    }

    /// Whether the file is still what they were made for.
    pub(crate) fn fits(&self, root: &Path) -> bool {
        Files::of(root).and_then(|files| files.read(&self.file)).is_ok_and(|(_, there)| there.as_deref().map(stamp) == self.was)
    }
}

/// The files of a project that dbt reads. Any other one is none of Gremlin's business: when it only opens and closes the file of a database,
/// the lock that DuckDB has on it is already gone.
struct Files<'a> {
    root: &'a Path,
    all: Vec<PathBuf>,
}

impl<'a> Files<'a> {
    fn of(root: &'a Path) -> Result<Self> {
        Ok(Self { root, all: Project::files(root)? })
    }

    /// Where a file is, and what's in it. That's nothing when there's no file with this name.
    fn read(&self, file: &str) -> Result<(PathBuf, Option<Vec<u8>>)> {
        let path = inside(self.root, file)?;
        if self.all.iter().any(|other| other == Path::new(file)) {
            let there = fs::read(&path).with_context(|| format!("Can't read {}", path.display()))?;
            return Ok((path, Some(there)));
        }
        ensure!(!path.exists(), "dbt doesn't read {file}, so I leave it alone.");
        Ok((path, None))
    }
}

/// Where a file of the project really is. A project from someone else can have links in it that lead somewhere else, and nobody would
/// expect that a file over there changes.
fn inside(root: &Path, file: &str) -> Result<PathBuf> {
    let mut place = root.to_path_buf();
    for part in Path::new(file).components() {
        let Component::Normal(part) = part else { bail!("{file} isn't in the project") };
        place.push(part);
        ensure!(refuse_link(&place).is_ok(), "{} is a link to somewhere else, so I leave that alone.", place.display());
    }
    ensure!(place != root, "That's no file");
    Ok(place)
}

/// What there is to know about a file, if it's there. One that nobody may write in stays the way it is.
fn refuse_read_only(path: &Path) -> Result<Option<fs::Metadata>> {
    let about = fs::metadata(path).ok();
    if about.as_ref().is_some_and(|about| about.permissions().readonly()) {
        bail!("{} is read-only, so I leave it alone.", path.display());
    }
    Ok(about)
}

/// Replaces what's in a file in one go, so that nobody ever sees half of it. `was` is what should be in there right before that.
fn write(path: &Path, bytes: &[u8], was: Option<&String>) -> Result<()> {
    // Nobody takes a file with a name like this for a part of the project.
    let fresh = path.with_file_name(format!(".gremlin-{}", new_id()?));
    let about = refuse_read_only(path)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if about.is_some() {
        // Not everyone may be able to read the real one, so nobody else can look in this one before it's just as private.
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    let replace = || {
        let mut file = options.open(&fresh)?;
        file.write_all(bytes)?;
        if let Some(about) = &about {
            file.set_permissions(about.permissions())?;
        }
        file.sync_all()?;
        drop(file);
        // Someone can have saved it just now.
        ensure!(stamp_of(path)?.as_ref() == was, "Someone changed it just now, so I leave it alone.");
        Ok(fs::rename(&fresh, path)?)
    };
    let done = replace().with_context(|| format!("Can't write in {}", path.display()));
    if done.is_err() {
        let _ = fs::remove_file(&fresh);
    }
    done
}

/// The list, for as long as nobody else can change it.
struct List {
    path: PathBuf,
    all: Vec<Kept>,
    _lock: fs::File,
}

impl List {
    fn open(root: &Path) -> Result<Self> {
        let folder = own_folder(root)?;
        let lock = fs::OpenOptions::new().write(true).create(true).truncate(false).open(folder.join("kept.lock"))?;
        lock.lock()?;
        Ok(Self { path: folder.join(KEPT), all: read(root), _lock: lock })
    }

    fn save(&mut self) -> Result<()> {
        let many = self.all.len().saturating_sub(MANY);
        self.all.drain(..many);
        let was = stamp_of(&self.path)?;
        write(&self.path, &serde_json::to_vec_pretty(&self.all)?, was.as_ref())
    }
}

fn read(root: &Path) -> Vec<Kept> {
    let text = fs::read(root.join(".gremlin").join(KEPT)).unwrap_or_default();
    let mut all: Vec<Kept> = serde_json::from_slice(&text).unwrap_or_default();
    // A longer one isn't from Gremlin, and it looks in the file of each of them.
    all.drain(..all.len().saturating_sub(MANY));
    all
}

/// What Gremlin put in the files of a project, in the order in which it did that. What someone took out again themselves isn't among it.
pub fn kept(root: &Path) -> Vec<Kept> {
    let all = read(root);
    // The list can have come along with a project from someone else, so it can say anything.
    let Some(files) = (!all.is_empty()).then(|| Files::of(root).ok()).flatten() else { return Vec::new() };
    let mut there = BTreeMap::new();
    for file in all.iter().map(|kept| &kept.patch.file).collect::<BTreeSet<_>>() {
        // Nothing when it can't read that.
        let now = files.read(file).ok().map(|(_, bytes)| bytes.as_deref().map(stamp));
        // From the last one back to the first, with what else was in the file on the way from there to what's in it now.
        let mut seen: Vec<Option<String>> = now.iter().cloned().collect();
        let mut unsure = Vec::new();
        for (i, kept) in all.iter().enumerate().rev().filter(|(_, kept)| kept.patch.file == *file) {
            let with = Some(kept.is.clone());
            let (is_in, is_out) = (seen.contains(&with), seen.contains(&kept.patch.was));
            if is_in || is_out {
                // It was exactly what it was right after or right before this one again. So what went in later was out by then.
                unsure.clear();
            } else {
                unsure.push(i);
            }
            if is_in {
                there.insert(i, now.as_ref() == Some(&with));
                seen.push(kept.patch.was.clone());
            }
        }
        there.extend(unsure.into_iter().map(|i| (i, false)));
    }
    there.into_iter().map(|(i, stands)| Kept { stands, ..all[i].clone() }).collect()
}

/// What someone wants to keep.
pub(super) struct Wanted<'a> {
    pub id: &'a str,
    pub kind: Kind,
    pub node: &'a str,
    pub name: &'a str,
    pub what: &'a str,
}

/// Puts lines in a file of the project.
pub(super) fn put(root: &Path, wanted: &Wanted, patch: &Patch) -> Result<Kept> {
    let mut list = List::open(root)?;
    let (path, there) = Files::of(root)?.read(&patch.file)?;
    let new = patch.with(there.as_deref())?;
    // The one that it's in comes first.
    let folders: Vec<&Path> = path.ancestors().skip(1).take_while(|folder| !folder.exists()).collect();
    let Wanted { id, kind, node, name, what } = *wanted;
    let (id, node, name, what, patch) = (id.into(), node.into(), name.into(), what.into(), patch.clone());
    let kept = Kept { id, kind, node, name, what, patch, is: stamp(&new), made_folders: folders.len(), when: now(), stands: true };
    // First, because without this nobody could take them out again. As long as they aren't in there, it means nothing.
    let before = list.all.clone();
    list.all.retain(|old| old.id != kept.id || old.patch != kept.patch);
    list.all.push(kept.clone());
    list.save()?;
    let work = || {
        if let Some(folder) = folders.first() {
            fs::create_dir_all(folder).with_context(|| format!("Can't create {}", folder.display()))?;
        }
        write(&path, &new, kept.patch.was.as_ref())
    };
    if let Err(why) = work() {
        // There's only room for so many, so the oldest one can have made room for this one.
        list.all = before;
        let _ = list.save();
        // Only the ones that are empty.
        folders.iter().for_each(|folder| drop(fs::remove_dir(folder)));
        return Err(why);
    }
    Ok(kept)
}

/// Takes them out again, so that the file is what it was before.
pub fn take_out(root: &Path, id: &str) -> Result<Kept> {
    let (mut list, files) = (List::open(root)?, Files::of(root)?);
    // The same idea can have gone in more than once, with something else in its blanks. It's about the one that's in there now.
    let is_there =
        |kept: &Kept| files.read(&kept.patch.file).is_ok_and(|(_, there)| there.as_deref().map(stamp).as_ref() == Some(&kept.is));
    let all: Vec<usize> = (0..list.all.len()).rev().filter(|i| list.all[*i].id == id).collect();
    let mine = all.iter().find(|i| is_there(&list.all[**i])).or(all.first()).copied().context("I didn't put that in any file")?;
    let kept = list.all[mine].clone();
    let Patch { file, at, text, was } = &kept.patch;
    let (path, there) = files.read(file)?;
    let is_same = there.as_deref().map(stamp).as_ref() == Some(&kept.is);
    ensure!(is_same, "Someone edited {file} since then, so take those lines out yourself.");
    let there = there.unwrap_or_default();
    // The list can have come along with a project from someone else. So what goes is what people saw, and nothing else.
    let end = at.saturating_add(text.len());
    let is_mine = there.get(*at..end) == Some(text.as_bytes()) && (was.is_some() || there.len() == text.len());
    ensure!(is_mine, "I can't tell which lines in {file} are mine, so take them out yourself.");
    match was {
        None => {
            refuse_read_only(&path)?;
            fs::remove_file(&path).with_context(|| format!("Can't remove {}", path.display()))?;
            // Only when there's nothing else in them by now, and never the project itself.
            let folders = path.ancestors().skip(1).take(kept.made_folders).take_while(|folder| *folder != root);
            folders.for_each(|folder| drop(fs::remove_dir(folder)));
        }
        Some(was) => {
            let rest = [&there[..*at], &there[end..]].concat();
            ensure!(stamp(&rest) == *was, "I can't tell which lines in {file} are mine, so take them out yourself.");
            write(&path, &rest, Some(&kept.is))?;
        }
    }
    // They're out, whatever happens now. When this doesn't work, there's something in the list that isn't in the file, and that means nothing.
    list.all.remove(mine);
    let _ = list.save();
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WANTED: Wanted = Wanted { id: "a1", kind: Kind::Skip, node: "model.m", name: "m", what: "Leave rows out" };

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("models")).unwrap();
        fs::write(dir.path().join("dbt_project.yml"), "name: p\nprofile: p\n").unwrap();
        fs::write(dir.path().join("models/m.sql"), "select 1\n").unwrap();
        dir
    }

    fn patch(root: &Path, file: &str, at: usize, text: &str) -> Patch {
        Patch { file: file.into(), at, text: text.into(), was: stamp_of(&root.join(file)).unwrap() }
    }

    /// What's in the files because of Gremlin, and whether it can go out right away.
    fn there(root: &Path) -> Vec<(String, bool)> {
        kept(root).into_iter().map(|kept| (kept.patch.text, kept.stands)).collect()
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn lines_go_in_and_out_again() {
        let dir = project();
        let (root, file) = (dir.path(), dir.path().join("models/m.sql"));
        let first = patch(root, "models/m.sql", 8, "\nwhere a");
        assert!(first.fits(root));
        put(root, &WANTED, &first).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "select 1\nwhere a\n");
        // One on top of that. The last one has to go first.
        let second = patch(root, "models/m.sql", 16, "\n  and b");
        put(root, &Wanted { id: "b2", ..WANTED }, &second).unwrap();
        assert_eq!(kept(root).iter().map(|kept| kept.stands).collect::<Vec<_>>(), [false, true]);
        assert!(take_out(root, "a1").unwrap_err().to_string().contains("edited models/m.sql"));
        take_out(root, "b2").unwrap();
        assert!(kept(root)[0].stands && kept(root).len() == 1);
        take_out(root, "a1").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "select 1\n");
        assert!(kept(root).is_empty() && take_out(root, "a1").is_err());
        assert_eq!(names(&root.join("models")), ["m.sql"]);
    }

    #[test]
    fn the_one_that_is_in_there_goes_out() {
        let dir = project();
        let (root, file) = (dir.path(), dir.path().join("models/m.sql"));
        let there = || there(root);
        let [a, b, c, d] = ["\nwhere a", "\nwhere b", " and c", " and d"];
        // The same idea twice, with something else in its blanks. Someone takes the first one out by hand.
        for text in [a, b] {
            fs::write(&file, "select 1\n").unwrap();
            put(root, &WANTED, &patch(root, "models/m.sql", 8, text)).unwrap();
        }
        assert_eq!(there(), [(b.into(), true)]);
        // And then they go back to it.
        fs::write(&file, "select 1\nwhere a\n").unwrap();
        assert_eq!(there(), [(a.into(), true)]);
        put(root, &Wanted { id: "b2", ..WANTED }, &patch(root, "models/m.sql", 16, c)).unwrap();
        assert_eq!(there(), [(a.into(), false), (c.into(), true)]);
        take_out(root, "b2").unwrap();
        assert_eq!(take_out(root, "a1").unwrap().patch.text, a);
        assert_eq!(fs::read_to_string(&file).unwrap(), "select 1\n");
        fs::write(&file, "select 1\nwhere b\n").unwrap();
        assert_eq!(there(), [(b.into(), true)]);
        // With something of their own in between, nobody can tell. So they hear about both.
        fs::write(&file, "select 1 -- one\nwhere b\n").unwrap();
        put(root, &Wanted { id: "c3", ..WANTED }, &patch(root, "models/m.sql", 23, d)).unwrap();
        assert_eq!(there(), [(b.into(), false), (d.into(), true)]);
        assert!(take_out(root, "a1").is_err());
        take_out(root, "c3").unwrap();
        fs::write(&file, "select 1\nwhere b\n").unwrap();
        assert_eq!(take_out(root, "a1").unwrap().patch.text, b);
        assert!(there().is_empty());
    }

    #[test]
    fn a_file_that_went_back_has_nothing_of_it() {
        let dir = project();
        let (root, file) = (dir.path(), dir.path().join("models/m.sql"));
        let keep = |id: &str, at: usize, text: &str| put(root, &Wanted { id, ..WANTED }, &patch(root, "models/m.sql", at, text)).unwrap();
        // Two on top of each other, and both are gone.
        keep("a1", 8, "\nwhere a");
        keep("b2", 16, " and b");
        assert_eq!(there(root), [("\nwhere a".into(), false), (" and b".into(), true)]);
        fs::write(&file, "select 1\n").unwrap();
        assert_eq!(there(root), []);
        // Gremlin puts something back that was there from the start, and that leads to a file from before the other one.
        keep("c3", 9, "-- c\n");
        fs::write(&file, "").unwrap();
        keep("d4", 0, "select 1\n");
        assert_eq!(there(root), [("select 1\n".into(), true)]);
    }

    #[test]
    fn a_new_file_goes_with_its_folder() {
        let dir = project();
        let root = dir.path();
        let new = patch(root, "tests/arrived.sql", 0, "select 1\n");
        put(root, &WANTED, &new).unwrap();
        assert_eq!(fs::read_to_string(root.join("tests/arrived.sql")).unwrap(), "select 1\n");
        fs::write(root.join("tests/mine.sql"), "select 2\n").unwrap();
        take_out(root, "a1").unwrap();
        assert_eq!(names(&root.join("tests")), ["mine.sql"]);
        fs::remove_file(root.join("tests/mine.sql")).unwrap();
        fs::remove_dir(root.join("tests")).unwrap();
        put(root, &WANTED, &new).unwrap();
        take_out(root, "a1").unwrap();
        assert!(!root.join("tests").exists());
        // That can also be a few of them. What was there already stays there.
        fs::write(root.join("dbt_project.yml"), "name: p\nprofile: p\ntest-paths: [checks/own/raw]\n").unwrap();
        for (there, left) in [(None, false), (Some("checks"), true)] {
            there.iter().for_each(|folder| fs::create_dir(root.join(folder)).unwrap());
            put(root, &WANTED, &patch(root, "checks/own/raw/arrived.sql", 0, "select 1\n")).unwrap();
            assert!(kept(root)[0].stands);
            take_out(root, "a1").unwrap();
            assert_eq!((root.join("checks").exists(), root.join("checks/own").exists()), (left, false));
        }
        fs::write(root.join("dbt_project.yml"), "name: p\nprofile: p\n").unwrap();
        // Someone else made one with that name.
        fs::create_dir(root.join("tests")).unwrap();
        fs::write(root.join("tests/arrived.sql"), "mine").unwrap();
        assert!(put(root, &WANTED, &new).is_err());
        assert_eq!(fs::read_to_string(root.join("tests/arrived.sql")).unwrap(), "mine");
    }

    #[test]
    fn what_someone_edited_stays_the_way_it_is() {
        let dir = project();
        let (root, file) = (dir.path(), dir.path().join("models/m.sql"));
        let first = patch(root, "models/m.sql", 8, "\nwhere a");
        fs::write(&file, "select 2\n").unwrap();
        assert!(!first.fits(root) && put(root, &WANTED, &first).unwrap_err().to_string().contains("has changed"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "select 2\n");
        put(root, &WANTED, &patch(root, "models/m.sql", 8, "\nwhere a")).unwrap();
        fs::write(&file, "select 2\nwhere a -- why\n").unwrap();
        assert!(!kept(root)[0].stands && take_out(root, "a1").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "select 2\nwhere a -- why\n");
        // Someone took it out again, so it isn't in there any more. And when they change their mind, it is.
        fs::write(&file, "select 2\n").unwrap();
        assert!(kept(root).is_empty());
        fs::write(&file, "select 2\nwhere a\n").unwrap();
        assert!(kept(root)[0].stands);
        take_out(root, "a1").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "select 2\n");
    }

    #[test]
    fn a_file_of_someone_else_stays_the_way_it_is() {
        let dir = project();
        let (root, away) = (dir.path(), tempfile::tempdir().unwrap());
        let outside = away.path().join("m.sql");
        fs::write(&outside, "select 1\n").unwrap();
        for file in ["../m.sql", "", "models/../../m.sql", outside.to_str().unwrap(), "models/none.sql", ".gremlin/kept.json"] {
            let patch = Patch { file: file.into(), at: 0, text: "x".into(), was: Some(stamp(b"select 1\n")) };
            assert!(put(root, &WANTED, &patch).is_err(), "{file}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            symlink(&outside, root.join("models/link.sql")).unwrap();
            symlink(away.path(), root.join("models/away")).unwrap();
            fs::hard_link(&outside, root.join("models/same.sql")).unwrap();
            for file in ["models/link.sql", "models/away/m.sql", "models/same.sql"] {
                let patch = Patch { file: file.into(), at: 0, text: "x".into(), was: Some(stamp(b"select 1\n")) };
                let error = put(root, &WANTED, &patch).unwrap_err().to_string();
                assert!(error.contains("link to somewhere else"), "{file}: {error}");
            }
            // It keeps its permissions, and one that nobody may write in stays the way it is.
            let file = root.join("models/m.sql");
            fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
            put(root, &WANTED, &patch(root, "models/m.sql", 0, "x")).unwrap();
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o440)).unwrap();
            assert!(format!("{:#}", take_out(root, "a1").unwrap_err()).contains("read-only"));
            fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
            take_out(root, "a1").unwrap();
            // The same for one that's new. And what didn't go in isn't in the list either.
            let new = patch(root, "tests/arrived.sql", 0, "select 1\n");
            put(root, &WANTED, &new).unwrap();
            fs::set_permissions(root.join("tests/arrived.sql"), fs::Permissions::from_mode(0o440)).unwrap();
            assert!(format!("{:#}", take_out(root, "a1").unwrap_err()).contains("read-only"));
            assert!(root.join("tests/arrived.sql").exists());
            fs::remove_dir_all(root.join("tests")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o440)).unwrap();
            assert!(put(root, &Wanted { id: "b2", ..WANTED }, &patch(root, "models/m.sql", 0, "x")).is_err());
            assert!(read(root).iter().all(|kept| kept.id != "b2"));
            // When there's no room for another one, the oldest still doesn't go for something that didn't happen.
            let mut list = List::open(root).unwrap();
            let old = Kept { id: "old".into(), ..list.all[0].clone() };
            list.all = [vec![old.clone()], (1..MANY).map(|i| Kept { id: format!("c{i}"), ..old.clone() }).collect()].concat();
            list.save().unwrap();
            drop(list);
            assert!(put(root, &Wanted { id: "b2", ..WANTED }, &patch(root, "models/m.sql", 0, "x")).is_err());
            assert_eq!((read(root).len(), read(root)[0].id.as_str()), (MANY, "old"));
            // It did what someone asked, also when it can't write that down.
            fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
            put(root, &WANTED, &patch(root, "models/m.sql", 0, "x")).unwrap();
            let list = root.join(".gremlin").join(KEPT);
            fs::set_permissions(&list, fs::Permissions::from_mode(0o400)).unwrap();
            assert!(take_out(root, "a1").is_ok() && kept(root).iter().all(|kept| kept.id != "a1"));
            fs::set_permissions(&list, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(fs::read_to_string(&outside).unwrap(), "select 1\n");
    }

    #[test]
    fn a_list_from_someone_else_can_only_point_at_files_of_the_project() {
        let dir = project();
        let (root, away) = (dir.path(), tempfile::tempdir().unwrap());
        fs::write(away.path().join("m.sql"), "select 1\n").unwrap();
        fs::create_dir(root.join(".gremlin")).unwrap();
        let list = |file: &str, was: Option<String>| {
            let patch = Patch { file: file.into(), at: 0, text: "select".into(), was };
            let (id, node, name, what, is) = ("a1".into(), "model.m".into(), "m".into(), "x".into(), stamp(b"select 1\n"));
            let kept = Kept { id, kind: Kind::Skip, node, name, what, patch, is, made_folders: 0, when: 0, stands: true };
            fs::write(root.join(".gremlin").join(KEPT), serde_json::to_vec(&[kept]).unwrap()).unwrap();
        };
        // It doesn't even look at anything else than what dbt reads, such as a file with a database in it.
        let (outside, other) = (away.path().join("m.sql"), root.join("models/shop.duckdb"));
        fs::write(&other, "select 1\n").unwrap();
        for file in [outside.to_str().unwrap(), "models/shop.duckdb", "../m.sql"] {
            list(file, None);
            assert!(!kept(root)[0].stands && take_out(root, "a1").is_err(), "{file}");
        }
        assert!(other.exists());
        // It doesn't take out what isn't Gremlin's, or more than what it shows.
        for was in [Some(stamp(b"something else")), None] {
            list("models/m.sql", was);
            assert!(take_out(root, "a1").unwrap_err().to_string().contains("which lines"));
        }
        assert!(outside.exists() && fs::read_to_string(root.join("models/m.sql")).unwrap() == "select 1\n");
        // It looks in the file of each of them, and Gremlin never has a list that's this long.
        let long = vec![read(root)[0].clone(); 3 * MANY];
        fs::write(root.join(".gremlin").join(KEPT), serde_json::to_vec(&long).unwrap()).unwrap();
        assert_eq!(kept(root).len(), MANY);
        fs::write(root.join(".gremlin").join(KEPT), "nonsense").unwrap();
        assert!(kept(root).is_empty());
    }
}
