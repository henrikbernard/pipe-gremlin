//! The files behind a step: which ones it uses, and which of them the steps write themselves.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::{lineage, production::hex};

/// Files with code in them, and how a comment starts there.
const CODE: [(&str, &str); 18] = [
    ("sql", "--"),
    ("py", "#"),
    ("sh", "#"),
    ("bash", "#"),
    ("zsh", "#"),
    ("ksh", "#"),
    ("mk", "#"),
    ("rb", "#"),
    ("r", "#"),
    ("pl", "#"),
    ("js", "//"),
    ("mjs", "//"),
    ("ts", "//"),
    ("go", "//"),
    ("java", "//"),
    ("kt", "//"),
    ("cs", "//"),
    ("php", "//"),
];
/// Bigger files than this aren't read. A change shows in their size and date.
const MAX_FILE: u64 = 4 << 20;
/// No more files than this for one step, not counting the ones with code in them.
const MAX_FILES: usize = 400;
/// The same for code. That comes first, so a folder full of data doesn't get in its way.
const MAX_CODE: usize = 2000;
/// And in one folder, Gremlin doesn't look any further than this.
const MAX_LOOK: usize = 20_000;
/// Of a bigger file, this much of the end is read. That's enough to see whether someone only added something to it.
const END: u64 = 64 << 10;
/// Two changes can leave the same date behind when there's less time than this between them.
const BLINK: Duration = Duration::from_secs(2);

/// What was in a file at some moment.
#[derive(Debug, Default)]
pub struct Page {
    /// Another one whenever someone wrote in the file, also when they wrote the same thing.
    stamp: (Option<SystemTime>, Option<SystemTime>, u64),
    /// Whether that also goes for someone who writes in it right after this.
    settled: bool,
    size: u64,
    /// The same for two files with the same in them. Of a very large one, it's only the size and the date.
    print: String,
    /// What's at the end of a very large one.
    end: String,
    /// What it's written in, as the end of a file name.
    kind: String,
    /// Only for code.
    text: Option<String>,
    /// Why nobody knows what's in it, if it can be code.
    trouble: Option<String>,
    leads: Vec<Lead>,
}

/// Something in the code that can be the name of another file.
#[derive(Debug)]
enum Lead {
    File(PathBuf),
    Folder(PathBuf),
}

impl Page {
    fn read(root: &Path, own: &Path, about: &Metadata, make: bool) -> Self {
        let path = root.join(own);
        let kind = if make { "mk".into() } else { kind(&path) };
        let large = about.len() > MAX_FILE;
        let found = if large { part(&path, about.len().saturating_sub(END), END) } else { fs::read(&path) };
        let code = comment(&kind).is_some();
        let trouble = match &found {
            // A file without an extension that's closed to Gremlin is usually the data of another program.
            Err(error) if code || (path.extension().is_none() && error.kind() != io::ErrorKind::PermissionDenied) => {
                Some(error.to_string())
            }
            // A lot of SQL is usually data as well.
            Ok(_) if large && code && kind != "sql" => Some(format!("it's bigger than {} MB", MAX_FILE >> 20)),
            _ => None,
        };
        let known = found.is_ok();
        let bytes = found.unwrap_or_default();
        let print = if large { format!("{} {:?}", about.len(), about.modified().ok()) } else { hex(&Sha256::digest(&bytes)) };
        let end = if large { hex(&Sha256::digest(&bytes)) } else { String::new() };
        let size = if large { about.len() } else { bytes.len() as u64 };
        let text = (code && !large).then(|| String::from_utf8_lossy(&bytes).into_owned());
        let leads = text.as_ref().map(|text| leads(root, own, &kind, text)).unwrap_or_default();
        let settled = known && changed(about).and_then(|at| at.elapsed().ok()).is_some_and(|age| age > BLINK);
        Self { stamp: stamp(about), settled, size, print, end, kind, text, trouble, leads }
    }

    fn is_same(&self, other: &Self) -> bool {
        self.stamp == other.stamp && self.print == other.print
    }

    /// Whether all of this is still at the start of the file, so someone only added something to it.
    fn starts(&self, path: &Path) -> bool {
        let (from, print) = if self.size > MAX_FILE { (self.size - END, &self.end) } else { (0, &self.print) };
        part(path, from, self.size - from)
            .is_ok_and(|bytes| bytes.len() as u64 == self.size - from && hex(&Sha256::digest(&bytes)) == *print)
    }
}

fn part(path: &Path, from: u64, size: u64) -> io::Result<Vec<u8>> {
    let (mut file, mut bytes) = (File::open(path)?, Vec::new());
    file.seek(SeekFrom::Start(from))?;
    file.take(size).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn stamp(about: &Metadata) -> (Option<SystemTime>, Option<SystemTime>, u64) {
    (about.modified().ok(), changed(about), about.len())
}

/// When something about a file changed. A program can give a file any date it likes, but it can't do that with this one.
#[cfg(unix)]
fn changed(about: &Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let at = Duration::new(about.ctime().try_into().ok()?, about.ctime_nsec().try_into().ok()?);
    SystemTime::UNIX_EPOCH.checked_add(at)
}

#[cfg(not(unix))]
fn changed(about: &Metadata) -> Option<SystemTime> {
    about.modified().ok()
}

/// A script without anything behind its name says on its first line what it's written in.
fn kind(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    match path.extension() {
        _ if name.starts_with("makefile") || name.starts_with("gnumakefile") => "mk".into(),
        Some(extension) => extension.to_string_lossy().to_lowercase(),
        None => {
            let start = part(path, 0, 200).unwrap_or_default();
            let start = String::from_utf8_lossy(&start).into_owned();
            let program = start.strip_prefix("#!").and_then(|rest| rest.lines().next()).unwrap_or_default();
            let kinds = [("python", "py"), ("node", "js"), ("ruby", "rb"), ("perl", "pl"), ("Rscript", "r"), ("php", "php"), ("sh", "sh")];
            kinds.iter().find(|(name, _)| program.contains(name)).map(|(_, kind)| kind.to_string()).unwrap_or_default()
        }
    }
}

fn comment(kind: &str) -> Option<&'static str> {
    CODE.iter().find(|(extension, _)| *extension == kind).map(|(_, comment)| *comment)
}

pub fn is_code(path: &Path) -> bool {
    comment(&kind(path)).is_some()
}

/// A file that a step uses.
#[derive(Clone, Debug)]
pub struct Source {
    /// Seen from the folder of the project.
    pub path: PathBuf,
    /// The first file that a command names is what it runs, so it was there before the command could write anything.
    pub first: bool,
    page: Arc<Page>,
}

impl Source {
    pub fn name(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// Only for code.
    pub fn text(&self) -> Option<&str> {
        self.page.text.as_deref()
    }

    /// Why nobody knows what's in it, if it can be code.
    pub fn trouble(&self) -> Option<&str> {
        self.page.trouble.as_deref()
    }

    /// The same as long as the same is in there.
    pub fn print(&self) -> &str {
        &self.page.print
    }

    pub fn is(&self, extension: &str) -> bool {
        self.page.kind == extension
    }

    pub fn is_shell(&self) -> bool {
        ["sh", "bash", "zsh", "ksh", "mk"].contains(&self.page.kind.as_str())
    }

    pub fn comment(&self) -> Option<&'static str> {
        comment(&self.page.kind)
    }

    /// A file with code that nobody can read.
    #[cfg(test)]
    pub fn broken(name: &str, why: &str) -> Self {
        let page = Page { trouble: Some(why.into()), ..Page::default() };
        Self { path: name.into(), first: false, page: Arc::new(page) }
    }
}

/// The files of a project. It remembers what was in them, so looking again takes almost no time.
#[derive(Debug)]
pub struct Library {
    root: PathBuf,
    /// By place, and whether a command says that it's a Makefile.
    pages: HashMap<(PathBuf, bool), Arc<Page>>,
}

impl Library {
    pub fn new(root: &Path) -> Self {
        Self { root: root.canonicalize().unwrap_or_else(|_| root.into()), pages: HashMap::new() }
    }

    /// The files that each of these commands uses, as they are now.
    pub fn find<'a>(&mut self, commands: impl IntoIterator<Item = &'a str>) -> Vec<Vec<Source>> {
        let mut look = Look { library: self, places: HashMap::new(), folders: HashMap::new(), open: HashMap::new() };
        commands.into_iter().map(|run| look.reach(run)).collect()
    }

    fn page(&mut self, own: &Path, make: bool) -> Option<Arc<Page>> {
        let about = fs::metadata(self.root.join(own)).ok()?;
        let key = (own.to_path_buf(), make);
        if let Some(page) = self.pages.get(&key).filter(|page| page.settled && page.stamp == stamp(&about)) {
            return Some(page.clone());
        }
        let page = Arc::new(Page::read(&self.root, own, &about, make));
        self.pages.insert(key, page.clone());
        Some(page)
    }
}

/// What's in a file, and the files that it leads to.
type Opened = (Arc<Page>, Vec<PathBuf>);

/// One time that someone looks through the project. Meanwhile, it only looks once at every place.
struct Look<'a> {
    library: &'a mut Library,
    places: HashMap<PathBuf, Option<PathBuf>>,
    folders: HashMap<PathBuf, Vec<PathBuf>>,
    open: HashMap<(PathBuf, bool), Option<Opened>>,
}

impl Look<'_> {
    /// The file at the end of this path, if it's one of the project.
    fn place(&mut self, path: &Path) -> Option<PathBuf> {
        if let Some(known) = self.places.get(path) {
            return known.clone();
        }
        let own = own(&self.library.root, path);
        self.places.insert(path.into(), own.clone());
        own
    }

    /// Everything in a folder, unless that's the whole project.
    fn within(&mut self, folder: &Path) -> Vec<PathBuf> {
        if let Some(known) = self.folders.get(folder) {
            return known.clone();
        }
        let real = folder.canonicalize().ok().filter(|path| path.is_dir() && *path != self.library.root);
        // What Python leaves there for itself says nothing that the code doesn't.
        let wanted = |name: &str| !name.starts_with('.') && name != "__pycache__";
        let walk = |path: PathBuf| {
            let all = WalkDir::new(path).max_depth(3).sort_by_file_name().into_iter();
            all.filter_entry(move |entry| entry.depth() == 0 || wanted(&entry.file_name().to_string_lossy()))
        };
        let all = real.into_iter().flat_map(walk).flatten().take(MAX_LOOK).filter(|file| file.file_type().is_file());
        let mut data = 0;
        let fits = |path: &PathBuf| {
            is_code(path) || {
                data += 1;
                data <= MAX_FILES
            }
        };
        let files: Vec<PathBuf> = all.map(|file| file.into_path()).filter(fits).collect();
        let files: Vec<PathBuf> = files.iter().filter_map(|file| self.place(file)).collect();
        self.folders.insert(folder.into(), files.clone());
        files
    }

    fn open(&mut self, own: &Path, make: bool) -> Option<Opened> {
        let key = (own.to_path_buf(), make);
        if let Some(known) = self.open.get(&key) {
            return known.clone();
        }
        let page = self.library.page(own, make);
        let found = page.map(|page| {
            let mut next = Vec::new();
            for lead in &page.leads {
                match lead {
                    Lead::File(path) => next.extend(self.place(path)),
                    Lead::Folder(path) => next.extend(self.within(path)),
                }
            }
            let mut seen = HashSet::new();
            next.retain(|path| seen.insert(path.clone()));
            (page, next)
        });
        self.open.insert(key, found.clone());
        found
    }

    /// Finds the files that a command uses: the ones it names, what those name in turn, and the modules that
    /// Python code imports. A folder counts with everything in it.
    fn reach(&mut self, run: &str) -> Vec<Source> {
        let root = self.library.root.clone();
        let mut queue: VecDeque<PathBuf> = VecDeque::new();
        let bare = |word: &str| word.trim_matches(['"', '\'', ';']).to_string();
        for word in run.split_whitespace().map(bare).filter(|word| !word.is_empty()) {
            queue.extend(self.within(&root.join(&word)));
            queue.extend(self.place(&root.join(&word)));
        }
        // Make has a file that nobody names, unless someone does.
        let parts: Vec<&str> = run.split_whitespace().collect();
        let mut chosen = None;
        if parts.iter().any(|part| ["make", "gmake"].contains(part)) {
            let named = parts.iter().position(|part| ["-f", "--file", "--makefile"].contains(part)).and_then(|at| parts.get(at + 1));
            chosen = named.and_then(|name| self.place(&root.join(name.trim_matches(['"', '\'']))));
            match &chosen {
                Some(own) => queue.push_back(own.clone()),
                None if named.is_some() => {}
                None => queue.extend(["GNUmakefile", "makefile", "Makefile"].iter().filter_map(|name| self.place(&root.join(name)))),
            }
        }
        queue.extend(words(run).into_iter().filter_map(|word| self.place(&root.join(word))));
        let mut modules = Vec::new();
        for pair in parts.windows(2).filter(|pair| pair[0] == "-m") {
            modules.extend(module_files(std::slice::from_ref(&root), pair[1]).iter().filter_map(|path| self.place(path)));
        }
        let named = parts.iter().take_while(|part| !["&&", "||", "|", ";"].contains(part)).map(|part| root.join(bare(part)));
        let first = named.collect::<Vec<_>>().iter().find_map(|path| self.place(path)).or_else(|| modules.first().cloned());
        queue.extend(modules);

        // Only code leads to more files, so the data comes after all of that.
        let (mut found, mut seen, mut data) = (Vec::new(), HashSet::new(), Vec::new());
        while let Some(own) = queue.pop_front() {
            if !seen.insert(own.clone()) {
                continue;
            }
            let named = chosen.as_ref() == Some(&own);
            if !named && !is_code(&root.join(&own)) {
                data.push(own);
            } else if found.len() < MAX_CODE
                && let Some((page, next)) = self.open(&own, named)
            {
                queue.extend(next);
                found.push((own, page));
            }
        }
        for own in data.into_iter().take(MAX_FILES) {
            found.extend(self.open(&own, false).map(|(page, _)| (own, page)));
        }
        found.into_iter().map(|(path, page)| Source { first: first.as_ref() == Some(&path), path, page }).collect()
    }
}

/// The place of a file seen from the project, if it's really in there and isn't hidden.
pub fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    own(&root.canonicalize().ok()?, path)
}

fn own(root: &Path, path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().ok()?;
    let own = path.strip_prefix(root).ok()?;
    let hidden = own.components().any(|part| matches!(part, Component::Normal(name) if name.to_string_lossy().starts_with('.')));
    (!hidden && path.is_file()).then(|| own.to_path_buf())
}

/// The words in a text that look like the name of a file.
fn words(text: &str) -> Vec<&str> {
    let part = |c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~'));
    let mut seen = HashSet::new();
    text.split(part).filter(|word| word.contains(['.', '/']) && seen.insert(*word)).collect()
}

/// Everything in this code that can lead to another file.
fn leads(root: &Path, own: &Path, kind: &str, text: &str) -> Vec<Lead> {
    let folder = root.join(own).parent().map(Path::to_path_buf).unwrap_or_default();
    let near = [folder.as_path(), root];
    let mut all: Vec<Lead> = words(text).into_iter().flat_map(|word| near.map(|near| Lead::File(near.join(word)))).collect();
    if kind == "py" {
        all.extend(imports(text, &folder, root).into_iter().map(Lead::File));
    }
    if kind != "sql" {
        for named in lineage::strings(text, comment(kind).unwrap_or("#")) {
            let named = named.trim_end_matches('/');
            if !named.is_empty() && named.len() < 200 && !named.contains(['\n', '*', '?']) && !named.starts_with('.') {
                all.extend(near.map(|near| Lead::Folder(near.join(named))));
            }
        }
    }
    all
}

/// Where a module can be. Python also runs the __init__.py of every folder on the way there.
fn module_files(folders: &[PathBuf], module: &str) -> Vec<PathBuf> {
    let path = module.replace('.', "/");
    let above: Vec<&Path> = Path::new(&path).ancestors().skip(1).filter(|folder| !folder.as_os_str().is_empty()).collect();
    folders
        .iter()
        .flat_map(|folder| {
            let own = [folder.join(format!("{path}.py")), folder.join(&path).join("__init__.py"), folder.join(&path).join("__main__.py")];
            own.into_iter().chain(above.iter().map(|package| folder.join(package).join("__init__.py"))).collect::<Vec<_>>()
        })
        .collect()
}

/// The files that a Python file imports, as far as they're in the project.
fn imports(text: &str, folder: &Path, root: &Path) -> Vec<PathBuf> {
    let near = [folder.to_path_buf(), root.to_path_buf(), root.join("src")];
    let mut files = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("import ") {
            files.extend(rest.split(',').filter_map(|part| part.split_whitespace().next()).flat_map(|module| module_files(&near, module)));
        } else if let Some((module, names)) = line.strip_prefix("from ").and_then(|rest| rest.split_once(" import ")) {
            let dots = module.chars().take_while(|c| *c == '.').count();
            let up = (1..dots).fold(folder.to_path_buf(), |at, _| at.parent().map(Path::to_path_buf).unwrap_or(at));
            let near = if dots > 0 { vec![up] } else { near.to_vec() };
            let module = module.trim_start_matches('.').trim();
            files.extend(module_files(&near, module));
            for name in names.split(',').filter_map(|part| part.trim_matches(['(', ')', ' ']).split_whitespace().next()) {
                files.extend(module_files(&near, if module.is_empty() { name.into() } else { format!("{module}.{name}") }.as_str()));
            }
        }
    }
    files
}

/// What a step did to a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Nothing that was in there is still where it was.
    Anew,
    /// Everything that was in there still is, with something after it. That's what happens to a log.
    Added,
    Gone,
}

/// What's new for a step since it ran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum News {
    #[default]
    Nothing,
    /// An earlier step wrote something else in a file that this one uses.
    Fed,
    /// Someone changed its code or a file that it uses.
    Changed,
}

/// What the steps did with a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Written {
    /// The step that wrote in it last.
    by: String,
    /// What was in it after that. Nothing if that step threw it away.
    left: String,
    /// The steps that write in it, and whether they only add something to its end.
    steps: BTreeMap<String, bool>,
    /// Whether it wasn't there before a step wrote it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    made: bool,
    /// It's code that was there already, so this can also have been someone's own change. If the step does it again the
    /// next time, it was the step.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unsure: bool,
}

impl Written {
    /// Whose work this is for a step, as long as nobody else changed it.
    fn whose(&self, step: &str, earlier: &impl Fn(&str) -> bool) -> Whose {
        // A step that only adds to a log doesn't care about what the others write there.
        if earlier(&self.by) && self.steps.get(step) != Some(&true) { Whose::Earlier } else { Whose::Own }
    }
}

/// Which step wrote in which file. What the steps write themselves is no reason to think that someone changed something.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Ledger(BTreeMap<String, Written>);

/// Whose work it is, what's in a file now.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// That of the step itself, or of one that comes later.
    Own,
    /// That of a step that comes earlier, so this one works with it.
    Earlier,
    /// Someone wrote or changed it, and none of the steps did.
    Someone,
}

/// The files of every step at two moments: right before one of them ran, and right after it.
pub struct Moments<'a> {
    pub before: Vec<&'a [Source]>,
    pub after: Vec<&'a [Source]>,
    /// The place of the step that ran.
    pub at: usize,
}

impl Moments<'_> {
    fn shelf<'a>(files: &[&'a [Source]]) -> BTreeMap<String, &'a Source> {
        files.iter().copied().flatten().map(|file| (file.name(), file)).collect()
    }
}

impl Ledger {
    /// A step ran, and what changed in the files meanwhile was its own work. That's all there is to go by, so someone
    /// who saves a file in that moment isn't noticed. Returns what it did to which file. `done` is whether it got to
    /// the end.
    pub fn add(&mut self, root: &Path, step: &str, done: bool, moments: &Moments) -> BTreeMap<String, Mark> {
        let (before, after) = (Moments::shelf(&moments.before), Moments::shelf(&moments.after));
        let first = moments.before[moments.at].iter().find(|file| file.first).map(Source::name);
        let mut marks = BTreeMap::new();
        for name in before.keys().chain(after.keys().filter(|name| !before.contains_key(*name))) {
            let (old, new) = (before.get(name), after.get(name));
            let is_code = old.or(new).is_some_and(|file| file.text().is_some());
            let mark = match (old, new) {
                (Some(old), Some(new)) if old.page.is_same(&new.page) => {
                    // A program that writes code does that every time. So the last time, it was someone else.
                    if let Some(known) = self.0.get_mut(name).filter(|known| done && is_code && !known.made) {
                        known.steps.remove(step);
                        if known.by == step || known.steps.is_empty() {
                            self.0.remove(name);
                        }
                    }
                    continue;
                }
                // Something was in there, and it still is. A program that writes the same thing again doesn't add to it.
                (Some(old), Some(new)) if (1..new.page.size).contains(&old.page.size) && old.page.starts(&root.join(&old.path)) => {
                    Mark::Added
                }
                (_, Some(_)) => Mark::Anew,
                // Nobody names it any more, but it's still there.
                (Some(old), None) if root.join(&old.path).exists() => continue,
                _ => Mark::Gone,
            };
            // What a command runs was there before it could do anything.
            if is_code && old.is_some() && first.as_ref() == Some(name) {
                continue;
            }
            let known = self.0.entry(name.clone()).or_default();
            known.unsure = is_code && old.is_some() && !known.made && !known.steps.contains_key(step);
            known.made |= old.is_none();
            known.by = step.into();
            known.left = new.map(|file| file.print().to_string()).unwrap_or_default();
            known.steps.insert(step.into(), mark == Mark::Added);
            marks.insert(name.clone(), mark);
        }
        marks
    }

    /// What a step had to work with, to compare with later. If someone changed its code meanwhile, that's still news.
    pub fn basis(&self, moments: &Moments) -> BTreeMap<String, String> {
        let print = |file: &Source| (file.name(), file.print().to_string());
        let theirs = |file: &&Source| file.text().is_some() && self.0.get(&file.name()).is_none_or(|known| known.unsure);
        let before = moments.before[moments.at].iter().filter(theirs);
        moments.after[moments.at].iter().chain(before).map(print).collect()
    }

    fn whose(&self, file: &Source, step: &str, earlier: &impl Fn(&str) -> bool) -> Whose {
        match self.0.get(&file.name()).filter(|known| !known.unsure) {
            Some(known) if known.left == file.print() => known.whose(step, earlier),
            // Someone who empties a file that a step fills again changes nothing.
            Some(_) if file.page.size == 0 => Whose::Own,
            _ => Whose::Someone,
        }
    }

    /// The files that the steps write themselves, as far as Gremlin can be sure of that.
    pub fn written(&self) -> BTreeSet<String> {
        self.0.iter().filter(|(_, known)| !known.unsure).map(|(name, _)| name.clone()).collect()
    }

    /// The files that say something about which version of a step this is.
    pub fn telling<'a>(&self, step: &str, files: &'a [Source], rests: bool, earlier: impl Fn(&str) -> bool) -> Vec<&'a Source> {
        let tells = |file: &&Source| match self.whose(file, step, &earlier) {
            Whose::Someone => true,
            // Any other step runs every time.
            Whose::Earlier => rests,
            Whose::Own => false,
        };
        files.iter().filter(tells).collect()
    }

    /// What's new in the files of a step since the last time that it ran.
    pub fn news(&self, root: &Path, step: &str, files: &[Source], then: &BTreeMap<String, String>, earlier: impl Fn(&str) -> bool) -> News {
        let new = files.iter().filter(|file| then.get(&file.name()).is_none_or(|print| print != file.print()));
        let found = new.map(|file| match self.whose(file, step, &earlier) {
            Whose::Someone => News::Changed,
            Whose::Earlier => News::Fed,
            Whose::Own => News::Nothing,
        });
        let missing = then.keys().filter(|name| !files.iter().any(|file| file.name() == **name) && !root.join(name).exists());
        let gone = missing.map(|name| match self.0.get(name).filter(|known| !known.unsure) {
            None => News::Changed,
            // That step threw it away itself.
            Some(known) if known.left.is_empty() && known.whose(step, &earlier) == Whose::Earlier => News::Fed,
            // Neither does someone who throws it away.
            Some(_) => News::Nothing,
        });
        found.chain(gone).max().unwrap_or_default()
    }

    /// Whether one of these steps wrote in a file that this one uses, so it can happen again.
    pub fn feeds(&self, files: &[Source], steps: &[&str]) -> bool {
        files.iter().filter_map(|file| self.0.get(&file.name())).any(|known| steps.iter().any(|step| known.steps.contains_key(*step)))
    }

    /// What was in a file after one of the steps wrote in it.
    pub fn left(&self, file: &str) -> Option<&str> {
        self.0.get(file).map(|known| known.left.as_str())
    }

    /// Whether that's all that this step does there.
    pub fn only_adds(&self, step: &str, file: &str) -> bool {
        self.0.get(file).and_then(|known| known.steps.get(step)) == Some(&true)
    }

    /// Forgets about files that nobody can see any more.
    pub fn keep(&mut self, wanted: impl Fn(&str) -> bool) {
        self.0.retain(|name, _| wanted(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEPS: [&str; 3] = ["fetch", "load", "marts"];

    /// A project with three steps that all use everything in the folder "work".
    struct Bench {
        folder: tempfile::TempDir,
        library: Library,
        ledger: Ledger,
        /// What the steps had to work with the last time.
        then: Vec<BTreeMap<String, String>>,
    }

    impl Bench {
        fn new(files: &[(&str, &str)]) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let bench =
                Self { library: Library::new(folder.path()), folder, ledger: Ledger::default(), then: vec![BTreeMap::new(); STEPS.len()] };
            files.iter().for_each(|(path, text)| bench.write(path, text));
            bench
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.folder.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn look(&mut self) -> Vec<Vec<Source>> {
            self.library.find(["sh fetch.sh work", "sh load.sh work", "sh marts.sh work"])
        }

        /// Something happens while this step runs.
        fn during(&mut self, step: &str, what: impl FnOnce(&Self)) -> String {
            let at = STEPS.iter().position(|name| *name == step).unwrap();
            let before = self.look();
            what(self);
            let after = self.look();
            let moments =
                Moments { before: before.iter().map(Vec::as_slice).collect(), after: after.iter().map(Vec::as_slice).collect(), at };
            let marks = self.ledger.add(self.folder.path(), step, true, &moments);
            self.then[at] = self.ledger.basis(&moments);
            marks.iter().map(|(file, mark)| format!("{file} {mark:?}")).collect::<Vec<_>>().join(", ")
        }

        fn news(&mut self) -> [News; 3] {
            let look = self.look();
            [0, 1, 2].map(|at| {
                let earlier = |name: &str| STEPS[..at].contains(&name);
                self.ledger.news(self.folder.path(), STEPS[at], &look[at], &self.then[at], earlier)
            })
        }

        /// Everything runs, and nobody does anything.
        fn quiet(&mut self) {
            STEPS.iter().for_each(|step| assert_eq!(self.during(step, |_| ()), ""));
            assert_eq!(self.news(), [News::Nothing; 3]);
        }
    }

    #[test]
    fn sees_what_a_step_does_to_a_file() {
        let mut bench = Bench::new(&[("work/a.log", "one\n")]);
        assert_eq!(bench.during("load", |b| b.write("work/a.log", "one\ntwo\n")), "work/a.log Added");
        assert!(bench.ledger.only_adds("load", "work/a.log"));
        assert_eq!(bench.during("load", |b| b.write("work/a.log", "two\nthree\n")), "work/a.log Anew");
        // The same thing, but it wrote it again.
        assert_eq!(bench.during("load", |b| b.write("work/a.log", "two\nthree\n")), "work/a.log Anew");
        assert!(!bench.ledger.only_adds("load", "work/a.log"));
        assert_eq!(bench.during("load", |_| ()), "");
        let gone = bench.during("load", |b| fs::remove_file(b.folder.path().join("work/a.log")).unwrap());
        assert_eq!((gone.as_str(), bench.ledger.left("work/a.log")), ("work/a.log Gone", Some("")));
        // Too large to read all of it.
        let large = "x".repeat(MAX_FILE as usize + 10);
        assert_eq!(bench.during("load", |b| b.write("work/b.log", &large)), "work/b.log Anew");
        assert_eq!(bench.during("load", |b| b.write("work/b.log", &format!("{large}more"))), "work/b.log Added");
        assert_eq!(bench.during("load", |b| b.write("work/b.log", &format!("{large}less, but longer"))), "work/b.log Anew");
    }

    #[test]
    fn what_the_steps_write_is_no_news_for_the_ones_before_them() {
        let mut bench = Bench::new(&[("work/in.csv", "1"), ("work/all.log", "old\n")]);
        bench.quiet();
        bench.during("load", |b| b.write("work/load.log", "1"));
        // The next one works with whatever the ones before it wrote.
        assert_eq!(bench.news(), [News::Nothing, News::Nothing, News::Fed]);
        bench.during("marts", |b| b.write("work/marts.log", "1"));
        assert_eq!(bench.news(), [News::Nothing; 3]);
        // A log that they all write in is no input for any of them.
        for step in STEPS.iter().chain(&STEPS) {
            bench.during(step, |b| b.write("work/all.log", &format!("{}{step}\n", part_of(b, "work/all.log"))));
        }
        assert_eq!(bench.news(), [News::Nothing; 3]);
        bench.during("fetch", |b| b.write("work/all.log", &format!("{}fetch\n", part_of(b, "work/all.log"))));
        assert_eq!(bench.news(), [News::Nothing; 3]);
        // Neither is it news when someone clears up.
        bench.write("work/all.log", "");
        fs::remove_file(bench.folder.path().join("work/load.log")).unwrap();
        assert_eq!(bench.news(), [News::Nothing; 3]);
        // But it is when they write something else in there, or in a file that no step writes.
        bench.write("work/load.log", "2");
        assert_eq!(bench.news(), [News::Changed; 3]);
        fs::remove_file(bench.folder.path().join("work/load.log")).unwrap();
        bench.write("work/in.csv", "2");
        assert_eq!(bench.news(), [News::Changed; 3]);
        bench.write("work/in.csv", "1");
        assert_eq!(bench.news(), [News::Nothing; 3]);
        fs::remove_file(bench.folder.path().join("work/in.csv")).unwrap();
        assert_eq!(bench.news(), [News::Changed; 3]);
    }

    fn part_of(bench: &Bench, path: &str) -> String {
        fs::read_to_string(bench.folder.path().join(path)).unwrap()
    }

    /// Nothing new today is news as well.
    #[test]
    fn a_step_can_give_the_next_one_nothing() {
        let mut bench = Bench::new(&[]);
        bench.during("fetch", |b| b.write("work/in.csv", "1"));
        bench.quiet();
        bench.during("fetch", |b| b.write("work/in.csv", ""));
        assert_eq!(bench.news(), [News::Nothing, News::Fed, News::Fed]);
        bench.quiet();
        bench.during("fetch", |b| b.write("work/in.csv", "1"));
        bench.quiet();
        bench.during("fetch", |b| fs::remove_file(b.folder.path().join("work/in.csv")).unwrap());
        assert_eq!(bench.news(), [News::Nothing, News::Fed, News::Fed]);
        bench.quiet();
        // The last one clears up after the others.
        bench.during("fetch", |b| b.write("work/in.csv", "1"));
        bench.during("load", |_| ());
        bench.during("marts", |b| fs::remove_file(b.folder.path().join("work/in.csv")).unwrap());
        assert_eq!(bench.news(), [News::Nothing; 3]);
    }

    /// What a step does is in its code, however much data there is around it.
    #[test]
    fn code_comes_before_data() {
        let mut bench = Bench::new(&[("work/z.py", "from deep import settings"), ("deep/settings.py", "x = 1")]);
        (0..MAX_FILES + 50).for_each(|i| bench.write(&format!("work/{i:03}.csv"), "1"));
        let files = &bench.look()[0];
        let code = files.iter().filter(|file| file.text().is_some()).map(Source::name).collect::<Vec<_>>();
        assert_eq!((code.join(" ").as_str(), files.len()), ("work/z.py deep/settings.py", MAX_FILES + 2));
    }

    /// A folder is something else that can't be read as a file.
    #[test]
    fn what_nobody_could_read_is_not_empty() {
        let bench = Bench::new(&[("work.py/in.csv", "1"), ("work.csv/in.csv", "1")]);
        let read = |name: &str| {
            let root = bench.folder.path();
            Page::read(root, Path::new(name), &fs::metadata(root.join(name)).unwrap(), false)
        };
        let page = read("work.py");
        assert!(page.trouble.is_some() && !page.settled, "{page:?}");
        assert!(read("work.csv").trouble.is_none());

        // The same goes for more code than Gremlin reads, but not for a lot of data.
        for (name, trouble) in [("all.sh", Some("it's bigger than 4 MB")), ("all.sql", None), ("all.csv", None)] {
            File::create(bench.folder.path().join(name)).unwrap().set_len(MAX_FILE + 1).unwrap();
            assert_eq!(read(name).trouble.as_deref(), trouble, "{name}");
        }
    }

    /// Python can still have an older copy of code that nobody may read any more.
    #[test]
    #[cfg(unix)]
    fn code_that_nobody_may_read_is_not_empty_either() {
        use std::os::unix::fs::PermissionsExt;
        let bench = Bench::new(&[("work.py", "1"), ("LOCK", "1")]);
        let read = |name: &str| {
            let path = bench.folder.path().join(name);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
            // Nothing is closed to root.
            fs::read(&path).is_err().then(|| Page::read(bench.folder.path(), Path::new(name), &fs::metadata(&path).unwrap(), false))
        };
        if let (Some(code), Some(data)) = (read("work.py"), read("LOCK")) {
            assert!(code.trouble.is_some() && data.trouble.is_none(), "{code:?} {data:?}");
        }
    }

    /// Someone saves an input while the load runs. That can't be told apart from the load doing it, but the next time can.
    #[test]
    fn someone_can_still_change_what_a_step_wrote_once() {
        let mut bench = Bench::new(&[("work/in.csv", "1")]);
        bench.quiet();
        bench.during("load", |b| b.write("work/in.csv", "2"));
        assert_eq!(bench.news()[1], News::Nothing);
        bench.write("work/in.csv", "3");
        assert_eq!(bench.news()[1], News::Changed);
    }

    #[test]
    fn code_that_changes_is_someones_own_change_at_first() {
        let mut bench = Bench::new(&[("load.sh", "one"), ("work/old.sql", "one")]);
        bench.quiet();
        // A step doesn't write the program that it runs, however often it looks that way.
        for text in ["two", "three", "four"] {
            assert_eq!(bench.during("load", |b| b.write("load.sh", text)), "");
            assert_eq!(bench.news()[1], News::Changed);
        }
        bench.quiet();
        // Other code can be its work, if it does that every time.
        bench.during("load", |b| b.write("work/old.sql", "two"));
        assert_eq!(bench.news(), [News::Changed, News::Changed, News::Changed]);
        bench.during("load", |b| b.write("work/old.sql", "three"));
        assert_eq!(bench.news(), [News::Nothing, News::Nothing, News::Fed]);
        // Once it doesn't, it isn't.
        bench.quiet();
        bench.during("load", |b| b.write("work/old.sql", "four"));
        assert_eq!(bench.news()[1], News::Changed);
        bench.quiet();
        // It wasn't there before, so it's clear who made it. Not every program writes something that's still right.
        bench.during("load", |b| b.write("work/new.sql", "one"));
        bench.during("marts", |_| ());
        assert_eq!(bench.news(), [News::Nothing; 3]);
        bench.quiet();
        bench.during("load", |b| b.write("work/new.sql", "two"));
        assert_eq!(bench.news(), [News::Nothing, News::Nothing, News::Fed]);
    }

    #[test]
    fn leaves_out_what_only_a_program_cares_about() {
        let files = [("work/a.sql", ""), ("work/__pycache__/a.cpython-312.pyc", ""), ("work/.venv/lib.py", ""), ("work/deep/b.csv", "")];
        let mut bench = Bench::new(&files);
        let names: Vec<String> = bench.look()[1].iter().map(Source::name).collect();
        assert_eq!(names, ["work/a.sql", "work/deep/b.csv"]);
    }
}
