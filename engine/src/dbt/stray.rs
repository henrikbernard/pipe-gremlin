//! Someone's own code can start dbt by itself, and then it works in the database that profiles.yml names. This finds out whether that
//! happens, and which profiles.yml that would be. It can't see everything that code can do. So dbt always hears where to look: at a
//! profiles.yml that Gremlin knows, or nowhere (`Step::profiles`). Only code that says itself where it is wins from that.

use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

use walkdir::WalkDir;

use crate::{
    pipeline::{Program, Settings, arguments},
    project::{PROFILES_DIR, profile_file},
};

/// Where dbt has to look for profiles.yml when it has no business in any database. There's nothing with this name, and dbt says so.
pub const NO_PROFILES: &str = "/gremlin-keeps-this-out-of-reach.invalid";

/// What can come before a program in a shell and still starts it, besides settings and options.
const STARTERS: [&str; 30] = [
    "!", "{", "bash", "command", "conda", "do", "else", "env", "eval", "exec", "hatch", "if", "mamba", "nice", "nohup", "pdm", "pipenv",
    "pipx", "pixi", "poetry", "run", "rye", "sh", "sudo", "then", "time", "timeout", "uv", "uvx", "xargs",
];
/// In other code, what gets a command as one piece of text has a name that ends like this.
const CALLS: [&str; 10] = ["system", "run", "call", "popen", "output", "split", "exec", "execsync", "command", "cmd"];
/// How people tell dbt where profiles.yml is.
const TOLD: [&str; 4] = ["--profiles-dir", "profiles_dir", PROFILES_DIR[0], PROFILES_DIR[1]];
/// How they tell it where the project is. Then it can start anywhere.
const FAR: [&str; 4] = ["--project-dir", "project_dir", "DBT_PROJECT_DIR", "DBT_ENGINE_PROJECT_DIR"];
/// The options that can come first and take a name that someone chose. That can be the name of a command as well, such as --target clean.
const NAMED: [&str; 7] = ["--log-path", "--profile", "--profiles-dir", "--project-dir", "--target", "--target-path", "-t"];
/// How code says that it's about the folder around another one.
const UP: [&str; 4] = ["..", "dirname", "pardir", "parent"];
/// How it says that it's about the home folder.
const HOME: [&str; 4] = ["~", "HOME", "home()", "homedir()"];
/// What dbt is called in code.
const NAMES: [&str; 2] = ["dbt", "DBT"];
const QUOTES: [char; 3] = ['"', '\'', '`'];
/// Nobody works in these folders.
const OTHERS: [&str; 5] = [".git", ".gremlin", "dbt_packages", "node_modules", "site-packages"];

/// What dbt does when code starts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Does {
    /// It gets packages, or it only tells something about itself. That's all that it can do without profiles.yml.
    Fetches,
    /// It looks at the project, and never at a database.
    Looks,
    Works,
}

/// One place where code starts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Start {
    does: Does,
    /// It says there which profiles.yml to use.
    told: bool,
}

fn does(command: &str) -> Option<Does> {
    match command {
        "deps" | "--version" | "--help" => Some(Does::Fetches),
        "clean" | "init" | "list" | "ls" | "parse" => Some(Does::Looks),
        "build" | "clone" | "compile" | "debug" | "docs" | "retry" | "run" | "run-operation" | "seed" | "show" | "snapshot" | "source"
        | "test" => Some(Does::Works),
        _ => None,
    }
}

/// What dbt has to do, going by the words that come after it.
fn order<'a>(words: impl Iterator<Item = &'a str>) -> Option<Does> {
    let mut last = "";
    words.map(|word| (std::mem::replace(&mut last, word), word)).find_map(|(before, word)| {
        // Such as dbt "$@". Nobody can tell what that does.
        let is_open = word.contains('$') && !before.starts_with('-');
        does(word).filter(|_| !NAMED.contains(&before)).or(is_open.then_some(Does::Works))
    })
}

/// What's in a program, without the lines that are only there to read. Those never go on in the next line, whatever is at the end.
fn code(program: &Program) -> String {
    let lines = program.text.lines().filter(|line| !line.trim_start().starts_with(program.sign));
    lines.collect::<Vec<_>>().join("\n").replace("\\\n", "")
}

/// Every place where a program starts dbt. Anything but a shell has to give it to something that starts programs, because it can also
/// just talk about it.
fn starts(program: &Program) -> Vec<Start> {
    // Most code has nothing to do with it, and there can be a lot of that.
    if !says(program.text, &NAMES) {
        return Vec::new();
    }
    let code = code(program);
    if program.is_shell {
        return code.lines().flat_map(in_shell).collect();
    }
    let same: String = code.chars().map(|c| if QUOTES.contains(&c) { '"' } else { c }).collect();
    [in_text(&code), in_lists(&same), in_python(&same)].concat()
}

fn says(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| text.contains(word))
}

/// Whether code goes to another folder, or starts something there.
fn moves(text: &str) -> bool {
    let is_move =
        |word: &str| ["cd", "popd", "pushd"].contains(&word) || word.starts_with("-C") || says(word, &["chdir", "cwd", "--directory"]);
    text.split(|c| !is_part(c) && c != '-').any(is_move)
}

/// Where a line for a shell starts it.
fn in_shell(line: &str) -> Vec<Start> {
    let start = |command: String| {
        let words: Vec<&str> = command.split_whitespace().map(|word| word.trim_matches(['"', '\'', '@', '(', ')'])).collect();
        let is_option = |at: usize| words[at].starts_with('-');
        let is_dbt = |at: &usize| {
            let (at, word) = (*at, words[at.to_owned()]);
            // Such as $(DBT) in a Makefile.
            let is_name = word.starts_with('$') && word.to_ascii_lowercase().contains("dbt");
            let is_it = is_name || ["dbt", "dbt.cli.main"].contains(&word) || (word.ends_with("/dbt") && !word.contains('='));
            // After an option, something else can have that name, such as in conda run -n dbt make test.
            let goes_on = || words.get(at + 1).is_some_and(|next| does(next).is_some() || next.starts_with(['-', '$']));
            is_it && (at == 0 || !is_option(at - 1) || goes_on())
        };
        let is_before = |at: usize| {
            let (word, name) = (words[at], words[at].rsplit('/').next().unwrap_or_default());
            let more = word.contains('=') || name.starts_with("python") || word.starts_with(|c: char| c.is_ascii_digit());
            more || is_option(at) || STARTERS.contains(&name) || (at > 0 && is_option(at - 1))
        };
        let at = (0..words.len()).find(is_dbt).filter(|at| (0..*at).all(is_before))?;
        let after = &words[at + 1..];
        // It can also be behind an option.
        let unknown = || after.iter().any(|word| word.contains('$')).then_some(Does::Works);
        Some(Start { does: order(after.iter().copied()).or_else(unknown)?, told: says(&command, &TOLD) })
    };
    commands(line).into_iter().filter_map(start).collect()
}

/// A command that isn't finished yet.
#[derive(Default)]
struct Open {
    text: String,
    /// The sign that ends it, when it's inside another one.
    end: Option<char>,
    /// The sign that ends the text in quotes that it's in now, and where that began.
    quote: Option<(char, usize)>,
}

impl Open {
    /// Ends the text in quotes. The answer has the commands in there, if it's for another shell, such as bash -c "cd shop && dbt run".
    fn unquote(&mut self) -> Vec<String> {
        let Some((_, from)) = self.quote.take() else { return Vec::new() };
        if self.text[from..].contains([';', '&', '|']) { commands(&self.text.split_off(from)) } else { Vec::new() }
    }
}

/// Cuts a line for a shell into commands. Where the shell fills something in, there's only a "$" left, with its name if it has one.
fn commands(line: &str) -> Vec<String> {
    // Those that have another one inside them wait for that.
    let (mut all, mut outside, mut now) = (Vec::new(), Vec::new(), Open::default());
    let mut rest = line.chars().peekable();
    while let Some(c) = rest.next() {
        let next = rest.peek().copied();
        let quote = now.quote.map(|(sign, _)| sign);
        if quote.map_or(matches!(c, '"' | '\''), |sign| sign == c) {
            if quote.is_some() {
                all.extend(now.unquote());
                now.text.push(c);
            } else {
                now.text.push(c);
                now.quote = Some((c, now.text.len()));
            }
        } else if quote == Some('\'') {
            now.text.push(c);
        } else if c == '\\' {
            now.text.extend([Some(c), rest.next()].into_iter().flatten());
        } else if quote.is_none() && now.end == Some(c) {
            let inside = std::mem::replace(&mut now, outside.pop().unwrap_or_default()).text;
            // In a Makefile, that can be the name of a setting.
            if inside.chars().all(is_part) {
                now.text.push_str(&inside);
            }
            all.push(inside);
        } else if c == '`' || (next == Some('(') && (c == '$' || (quote.is_none() && matches!(c, '<' | '>')))) {
            let end = if c == '`' { Some(c) } else { rest.next().map(|_| ')') };
            now.text.push('$');
            outside.push(std::mem::replace(&mut now, Open { end, ..Open::default() }));
        } else if c == '$' && next == Some('{') {
            let mut depth = 0;
            let inside = rest.by_ref().take_while(|c| {
                depth += i32::from(*c == '{') - i32::from(*c == '}');
                depth > 0
            });
            let inside: String = inside.collect();
            now.text.push('$');
            now.text.extend(inside.chars().skip(1).take_while(|c| is_part(*c)));
        } else if quote.is_none() && matches!(c, ';' | '&' | '|' | '(' | ')') {
            all.push(std::mem::take(&mut now.text));
        } else {
            now.text.push(c);
        }
    }
    for mut open in outside.into_iter().chain([now]) {
        // The rest of that text is on the next line.
        all.extend(open.unquote());
        all.push(open.text);
    }
    all
}

fn is_part(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where other code has it in one piece of text, such as os.system("dbt build").
fn in_text(code: &str) -> Vec<Start> {
    let low = code.to_ascii_lowercase();
    let is_command = |at: usize| {
        // An f in front of it only says that there are settings in it.
        let before = low[..at].trim_end_matches(|c: char| c.is_whitespace() || "(=:[f".contains(c));
        CALLS.iter().any(|call| before.ends_with(call))
    };
    // It ends with the same quote, and there can be others in it. In Python, it can also be between three of them.
    let cut = |(at, quote): (usize, &str)| {
        let quote = Some(quote.repeat(3)).filter(|three| code[at..].starts_with(three)).unwrap_or(quote.into());
        let text = &code[at + quote.len()..];
        let (end, _) = text.match_indices(&quote).find(|(end, _)| !text[..*end].ends_with('\\'))?;
        Some((&text[..end], &text[end + quote.len()..]))
    };
    let is_first = |(at, quote): &(usize, &str)| !code[..*at].ends_with(quote) && is_command(*at);
    let texts = code.match_indices(QUOTES).filter(is_first).filter_map(cut);
    let starts = texts.flat_map(|(text, rest)| {
        // Such as f"dbt {what}" or "dbt " + what.
        let more = if rest.trim_start().starts_with(['+', '%', '.']) { " $" } else { "" };
        (text.replace('{', "$") + more).lines().flat_map(in_shell).collect::<Vec<_>>()
    });
    starts.collect()
}

/// Where other code has it in a list of words, such as ["dbt", "build"] or ["dbt", *options].
fn in_lists(code: &str) -> Vec<Start> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let start = |(at, name): (usize, &str)| {
        let quote = code[..at].rfind('"')?;
        // It can be a whole path, such as ".venv/bin/dbt".
        let (path, rest) = (&code[quote + 1..at], &code[at + name.len()..]);
        let rest = rest.strip_prefix(".cli.main").unwrap_or(rest).strip_prefix("\",").filter(|_| path.is_empty() || path.ends_with('/'))?;
        let all = &rest[..rest.find([']', ')']).unwrap_or(rest.len())];
        let (told, mut last) = (says(all, &TOLD), "");
        for item in all.split(',') {
            let Some(word) = item.strip_prefix('"').map(|item| item.trim_end_matches('"')) else {
                // Whatever that is, it's what dbt has to do.
                let is_program = ["[", "\"run\",", "\"-m\","].iter().any(|before| code[..quote].ends_with(before));
                return (is_program && !item.is_empty()).then_some(Start { does: Does::Works, told });
            };
            let does = does(word).filter(|_| !NAMED.contains(&last));
            if does.is_some() || !(word.starts_with('-') || last.starts_with('-')) {
                return does.map(|does| Start { does, told });
            }
            last = word;
        }
        None
    };
    code.match_indices("dbt").filter_map(start).collect()
}

/// Where Python uses it without starting a program, with dbtRunner().invoke(["run"]).
fn in_python(code: &str) -> Vec<Start> {
    if !code.contains("dbtRunner(") {
        return Vec::new();
    }
    let calls = code.split(".invoke(").skip(1).map(arguments);
    let starts = calls.map(|given| {
        let does = order(given.split('"').skip(1).step_by(2));
        Start { does: does.unwrap_or(Does::Works), told: says(given, &TOLD) }
    });
    let starts: Vec<Start> = starts.collect();
    // It can also be somewhere else.
    if starts.is_empty() { vec![Start { does: Does::Works, told: false }] } else { starts }
}

/// Every folder of this project, seen from there. What's in packages and tools is somebody else's.
fn folders(root: &Path) -> Vec<PathBuf> {
    let is_other =
        |path: &Path| path.file_name().is_some_and(|name| OTHERS.iter().any(|other| name == *other)) || path.join("pyvenv.cfg").exists();
    // A link can lead to a folder as well, but not everything in there belongs to the project.
    let walk =
        WalkDir::new(root).into_iter().filter_entry(|entry| entry.depth() == 0 || (entry.path().is_dir() && !is_other(entry.path())));
    let mut all: Vec<PathBuf> = walk.flatten().filter_map(|entry| Some(entry.path().strip_prefix(root).ok()?.into())).collect();
    all.sort();
    all
}

/// The dbt projects in this folder, seen from there. One can have another one in it.
pub fn projects(root: &Path) -> Vec<PathBuf> {
    folders(root).into_iter().filter(|folder| root.join(folder).join("dbt_project.yml").is_file()).collect()
}

/// What the programs of a step have to do with dbt.
#[derive(Debug, PartialEq)]
pub struct Found {
    /// The first one that has dbt work in a database.
    pub works: Option<String>,
    /// Every time that one says itself where profiles.yml is, with every file that it can mean by that. That's none when nobody can tell.
    pub told: Vec<(String, BTreeSet<PathBuf>)>,
    /// Every file that dbt can find by itself. None when it doesn't have to.
    pub usual: Option<BTreeSet<PathBuf>>,
}

/// Finds out what these have to do with dbt. The first one is the command of the step itself.
pub fn find(root: &Path, programs: &[Program], settings: &Settings) -> Found {
    let starts = programs.iter().flat_map(|program| starts(program).into_iter().map(move |start| (program, start)));
    let starts: Vec<(&Program, Start)> = starts.collect();
    let (mut told, mut apart) = (Vec::new(), 0);
    for (program, folder) in programs.iter().flat_map(told_in) {
        let files = folder.map(|folder| inside(root, programs, &folder)).unwrap_or_default();
        apart += usize::from(!files.is_empty());
        told.push((program.name.clone(), files));
    }
    // What isn't a part of any command is for all of them.
    let is_told = apart > starts.iter().filter(|(_, start)| start.told).count();
    let needs = !is_told && starts.iter().any(|(_, start)| start.does != Does::Fetches && !start.told);
    let works = starts.iter().find(|(_, start)| start.does == Does::Works).map(|(program, _)| program.name.clone());
    Found { works, told, usual: needs.then(|| usual(root, programs, settings)) }
}

/// Every time that a program says where profiles.yml is, with the folder if it's there in so many words.
fn told_in<'a>(program: &'a Program<'a>) -> Vec<(&'a Program<'a>, Option<String>)> {
    let code = code(program);
    // Such as echo "$DBT_PROFILES_DIR". That only reads what Gremlin set.
    let is_read = |at: usize| code[..at].ends_with('$') || code[..at].ends_with("${");
    let all = TOLD.into_iter().flat_map(|name| code.match_indices(name).map(move |(at, _)| (name, at)));
    let all = all.filter(|(_, at)| !is_read(*at)).map(|(name, at)| given(name, &code[at + name.len()..], program.is_shell));
    all.map(|folder| (program, folder.map(String::from))).collect()
}

/// What code says after one of those names, such as --profiles-dir=ops or "DBT_PROFILES_DIR": "ops".
fn given<'a>(name: &str, rest: &'a str, is_shell: bool) -> Option<&'a str> {
    let after = rest.strip_prefix(QUOTES);
    // Without quotes, it's something else that has the folder in it.
    let has_quotes = after.is_some() || name == "profiles_dir";
    let rest = after.map_or(rest, |rest| rest.strip_prefix(']').unwrap_or(rest));
    // A Makefile has two more signs for this.
    let sign = rest.trim_start();
    let more = [":=", "?="].iter().find_map(|more| sign.strip_prefix(more));
    let value = match more.or_else(|| sign.strip_prefix(['=', ':', ','])) {
        // In a shell, a space after that means that there's nothing in it.
        Some(value) if !has_quotes && rest.starts_with('=') => value,
        Some(value) => value.trim_start(),
        None if name.starts_with('-') && rest.starts_with([' ', '\t']) => rest.trim_start(),
        None => return None,
    };
    word(value, is_shell).map(|(word, _)| word).filter(|_| !has_quotes || value.starts_with(QUOTES))
}

/// The first word, if it's there in so many words, and what comes after it.
fn word(text: &str, is_shell: bool) -> Option<(&str, &str)> {
    // Without quotes, a comma or a bracket is a part of it.
    let is_end = |c: char| c.is_whitespace() || ";&|<>)".contains(c);
    let has_quotes = text.starts_with(QUOTES);
    let (word, rest) = match text.chars().next()? {
        quote if has_quotes => text[1..].split_once(quote)?,
        _ => text.split_at(text.find(|c| is_end(c) || QUOTES.contains(&c)).unwrap_or(text.len())),
    };
    // All of it can be in quotes, together with what's before it.
    let behind = rest.strip_prefix(QUOTES);
    let after = behind.unwrap_or(rest);
    let in_code = !is_shell && (has_quotes || behind.is_some());
    // In code, something can still come behind those, such as "ops" + name.
    let is_whole = match after.chars().next() {
        Some(_) if in_code && after.trim_start().starts_with(['+', '%', '/', '.']) => false,
        Some(c) => is_end(c) || (in_code && ",]}:".contains(c)),
        None => true,
    };
    (is_whole && !word.is_empty()).then_some((word, rest))
}

/// Every profiles.yml that someone can mean with this folder. It counts from where dbt starts.
fn inside(root: &Path, programs: &[Program], folder: &str) -> BTreeSet<PathBuf> {
    let folder = at_home(folder);
    let places = if folder.is_absolute() { vec![root.into()] } else { places(root, programs) };
    let files = places.iter().map(|place| place.join(&folder).join("profiles.yml"));
    files.filter(|file| file.is_file()).map(tidy).collect()
}

/// Every folder where dbt can start. Mostly, nobody can tell which one that is.
fn places(root: &Path, programs: &[Program]) -> Vec<PathBuf> {
    if let Some(base) = base(root, programs) {
        return vec![base];
    }
    let own = folders(root).into_iter().map(|folder| root.join(folder));
    // The code can also go to another one, and then that's in there.
    let is_sign = |c: char| c.is_whitespace() || QUOTES.contains(&c) || "=,;&|()".contains(c);
    let named = programs.iter().flat_map(|program| program.text.split(is_sign)).filter(|word| word.contains('/'));
    let goes = |words: &[&str]| programs.iter().any(|program| says(program.text, words));
    let above = root.ancestors().skip(1).take(if goes(&UP) { 2 } else { 0 }).map(Path::to_path_buf);
    let home = std::env::home_dir().filter(|_| goes(&HOME));
    own.chain(named.map(|word| root.join(at_home(word)))).chain(above).chain(home).collect()
}

/// A file has the same path every time, whatever way the code takes to get there.
fn tidy(file: PathBuf) -> PathBuf {
    let mut short = PathBuf::new();
    for part in file.components() {
        if part == Component::ParentDir {
            short.pop();
        } else {
            short.push(part);
        }
    }
    // With a link in it, that can be another place.
    let is_same = file.canonicalize().is_ok_and(|real| short.canonicalize().is_ok_and(|other| other == real));
    if is_same { short } else { file }
}

fn at_home(folder: &str) -> PathBuf {
    let inside = ["~/", "$HOME/", "${HOME}/"].iter().find_map(|home| folder.strip_prefix(home));
    inside.and_then(|rest| Some(std::env::home_dir()?.join(rest))).unwrap_or_else(|| folder.into())
}

/// The folder where dbt starts, as far as that's certain: when nothing but the command of the step has to do with it, and that doesn't go
/// anywhere, or only at the very beginning.
fn base(root: &Path, programs: &[Program]) -> Option<PathBuf> {
    let (command, files) = programs.split_first()?;
    let goes_on = |rest: &str| ["&&", ";", "\n"].iter().any(|sign| rest.trim_start_matches(' ').starts_with(sign));
    let (folder, rest) = match command.text.trim_start().strip_prefix("cd ") {
        Some(rest) => word(rest, true).filter(|(_, rest)| goes_on(rest))?,
        None => ("", command.text),
    };
    // A script that the same shell reads can go somewhere too, such as with ". ./setup.sh". The one of a venv doesn't.
    let reads = |command: String| {
        let mut words = command.split_whitespace().skip_while(|word| STARTERS.contains(word));
        matches!(words.next(), Some("." | "source"))
            && !words.next().is_some_and(|file| file.trim_end_matches(QUOTES).ends_with("/activate"))
    };
    let is_certain = !moves(rest) && !rest.lines().flat_map(commands).any(reads) && !files.iter().any(|file| says(file.text, &NAMES));
    Some(root.join(at_home(folder))).filter(|folder| is_certain && folder.is_dir())
}

/// Every profiles.yml that dbt can find when nobody says where it is.
fn usual(root: &Path, programs: &[Program], settings: &Settings) -> BTreeSet<PathBuf> {
    if let Some(folder) = PROFILES_DIR.iter().filter_map(|name| settings.get(name)).find(|folder| !folder.is_empty()) {
        return inside(root, programs, &folder);
    }
    // It looks in the folder where it starts, and then in the home folder.
    if let Some(base) = base(root, programs) {
        return profile_file(&base).into_iter().collect();
    }
    let moves = programs.iter().any(|program| moves(program.text));
    let is_far = programs.iter().any(|program| says(program.text, &FAR)) || FAR.iter().any(|name| settings.get(name).is_some());
    let mut places = match (moves, is_far) {
        (false, _) => Vec::new(),
        (true, false) => projects(root),
        (true, true) => folders(root),
    };
    // Code that goes to a folder mostly has its name in it.
    let is_name = |c: char| c.is_alphanumeric() || "_-.".contains(c);
    let words: BTreeSet<&str> = programs.iter().flat_map(|program| program.text.split(|c| !is_name(c))).collect();
    let is_there = |place: &PathBuf| place.file_name().map_or(!is_far, |name| words.contains(&*name.to_string_lossy()));
    if places.iter().any(is_there) {
        places.retain(is_there);
    }
    // Without --project-dir, it has to start in the folder of a project.
    if !moves || is_far {
        places.push(PathBuf::new());
    }
    places.iter().filter_map(|place| profile_file(&root.join(place))).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn program<'a>(text: &'a str, sign: &'static str, is_shell: bool) -> Program<'a> {
        Program { name: "it".into(), text, sign, is_shell }
    }

    #[test]
    fn knows_when_code_starts_dbt() {
        use Does::*;
        let all = |program: Program| starts(&program).iter().map(|start| (start.does, start.told)).collect::<Vec<_>>();
        let shell = |line: &str| all(program(line, "#", true));
        for line in [
            "dbt build --project-dir transform",
            "cd transform && dbt --no-use-colors run",
            "cd transform; DBT_TARGET=dev exec ../.venv/bin/dbt test",
            "uv run --project tools dbt build",
            "timeout 10m poetry run dbt snapshot",
            "conda run -n shop dbt seed",
            "bash -c \"dbt compile\"",
            "bash -c \"cd transform && dbt compile --vars \\\"{day: 1}\\\"\"",
            "sh -c '(dbt compile)' && echo \"it's done\"",
            "bash -c \"cd transform; dbt compile",
            "python3.12 -m dbt.cli.main run-operation tidy",
            ".venv/bin/python -m dbt.cli.main \"$@\"",
            "/usr/bin/env dbt run",
            "uv run --quiet dbt build",
            "conda run -n dbt dbt run",
            "if ! dbt source freshness; then exit 1; fi",
            "\t@dbt \\\n  docs generate",
            "# Every table. \\\ndbt \\\n  build",
            "tidy() { dbt test; }",
            // The shell fills something in first.
            "dbt --log-level \"${LOG_LEVEL:-info}\" run",
            "dbt --vars \"$(cat vars.yml)\" --target `cat target` build",
            "dbt --vars '{day: 1}' run",
            "DAY=$(date +%F) dbt run",
            "rows=$(dbt show --inline 'select 1')",
            "dbt --target clean --project-dir parse build",
            "echo `dbt test`",
            // Whatever that turns out to be.
            "dbt \"$@\"",
            "dbt \"$ACTION\" --select clean",
            "dbt --quiet \"$@\"",
            "dbt $(ARGS)",
            "$(DBT) build",
            "\"${DBT:-dbt}\" run",
            "uv run --project $DBT_HOME dbt run",
        ] {
            assert_eq!(shell(line), [(Works, false)], "{line}");
        }
        assert_eq!(shell("dbt deps && dbt parse && dbt seed"), [(Fetches, false), (Looks, false), (Works, false)]);
        assert_eq!(
            shell("dbt seed --profiles-dir ops; DBT_PROFILES_DIR=ops dbt run; dbt test"),
            [(Works, true), (Works, true), (Works, false)]
        );
        assert_eq!(shell("dbt show --inline \"select max(id) from big where a & b\" --profiles-dir ops > n"), [(Works, true)]);
        assert_eq!(shell("dbt ls --select run"), [(Looks, false)]);
        assert_eq!(shell("dbt --version > \"$OUT\""), [(Fetches, false)]);
        for line in [
            "echo dbt run is next",
            "# dbt build",
            "./dbt_exporter run",
            "pip install dbt",
            "command -v dbt",
            "docker compose run dbt build",
            "python load.py --for dbt",
            "FROM=/srv/dbt make build",
            "uv run --project $DBT_HOME python load.py --day $DAY",
            "conda run -n dbt make test",
            "uv run --directory /srv/dbt make build",
        ] {
            assert_eq!(shell(line), [], "{line}");
        }

        let other = |code: &str, sign: &'static str| all(program(code, sign, false));
        for code in [
            "subprocess.run([\"dbt\", 'build', *more])",
            "subprocess.run([\".venv/bin/dbt\", \"build\"], check=True)",
            "subprocess.run([sys.executable, '-m', 'dbt.cli.main', *words])",
            "subprocess.check_call(\n    ['dbt', '--target', 'dev', 'run'],\n)",
            "def dbt(*words):\n    subprocess.run(['dbt', *words], check=True)",
            "subprocess.run(['uv', 'run', 'dbt', command])",
            "subprocess.run(['dbt', '--target', 'clean', 'build'])",
            "os.system(f'dbt run --vars {day}')",
            "os.system(f'dbt {command}')",
            "os.system('dbt ' + command)",
            "os.system('cd transform && dbt build')",
            "cmd = \"dbt --quiet seed\"",
            "BashOperator(task_id='models', bash_command='dbt build')",
            "dbtRunner().invoke(['run'])",
            "dbtRunner().invoke(['-t', 'clean', 'run'])",
            "dbtRunner().invoke(words)",
            "dbt = dbtRunner()",
            "subprocess.run(\"\"\"\ncd transform\ndbt run\n\"\"\", shell=True)",
            "subprocess.run(\"echo 'now' && dbt run\", shell=True)",
        ] {
            assert_eq!(other(code, "#"), [(Works, false)], "{code}");
        }
        for code in ["execSync(`dbt build`)", "execSync(`dbt ${command}`)", "exec.Command(\"dbt\", \"build\")"] {
            assert_eq!(other(code, "//"), [(Works, false)], "{code}");
        }
        let two = "dbt = dbtRunner()\ndbt.invoke(['deps'])\ndbt.invoke(['run'], profiles_dir='ops')";
        assert_eq!(other(two, "#"), [(Fetches, false), (Works, true)]);
        for code in [
            "subprocess.run(['dbt', 'run', '--profiles-dir', OPS])",
            "subprocess.run(\"dbt run --vars '{day: 1}' --profiles-dir ops\", shell=True)",
            "subprocess.run(\"dbt run --vars \\\"{day: 1}\\\" --profiles-dir ops\", shell=True)",
            "subprocess.run('''\ndbt run --vars '{day: 1}' --profiles-dir ops\n''', shell=True)",
        ] {
            assert_eq!(other(code, "#"), [(Works, true)], "{code}");
        }
        assert_eq!(other("subprocess.run(['dbt', 'ls'])", "#"), [(Looks, false)]);
        for code in [
            "print('dbt run comes next')",
            "# subprocess.run(['dbt', 'build'])",
            "TOOLS = ['dbt', 'airflow']",
            "log('dbt', version)",
            "names = ['dbt',]",
            "\"\"\"Loads what dbt build needs.\"\"\"",
        ] {
            assert_eq!(other(code, "#"), [], "{code}");
        }
    }

    #[test]
    fn finds_every_profile_that_dbt_can_use() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let make = |path: &str, text: &str| {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(root.join(path), text).unwrap();
        };
        for folder in ["transform", "transform/extra", "a/b/c/d", ".venv/x", "dbt_packages/x"] {
            make(&format!("{folder}/dbt_project.yml"), "");
        }
        make(".venv/pyvenv.cfg", "");
        assert_eq!(projects(root), ["a/b/c/d", "transform", "transform/extra"].map(PathBuf::from));

        for folder in ["ops", "ops two", "tools", "dbt_packages/x"] {
            make(&format!("{folder}/profiles.yml"), "");
        }
        let short = |all: &BTreeSet<PathBuf>| {
            all.iter().map(|file| file.strip_prefix(root).unwrap_or(file).display().to_string()).collect::<Vec<_>>()
        };
        let look = |code: &str, is_shell: bool| {
            let programs = [program("make models", "#", true), program(code, "#", is_shell)];
            find(root, &programs[usize::from(is_shell)..], &Settings::read(root))
        };
        let told = |code: &str, is_shell: bool| look(code, is_shell).told.iter().map(|(_, files)| short(files)).collect::<Vec<_>>();
        for (code, is_shell) in [
            ("dbt build --profiles-dir ops", true),
            ("dbt build --profiles-dir=./ops", true),
            ("dbt build --profiles-\\\ndir ops", true),
            ("dbt deps; DBT_PROFILES_DIR=ops dbt run", true),
            ("DBT_PROFILES_DIR=ops .venv/bin/dbt run", true),
            ("export DBT_PROFILES_DIR := ops\nmodels:\n\tdbt run", true),
            ("DBT_PROFILES_DIR ?= ops", true),
            ("export DBT_ENGINE_PROFILES_DIR='ops'; dbt seed; dbt run", true),
            ("bash -c \"dbt run --profiles-dir 'ops'\"", true),
            ("cd tools && dbt build --project-dir ../transform --profiles-dir ../ops/../ops", true),
            ("dbtRunner().invoke(['run'], profiles_dir='ops')", false),
            ("subprocess.run(['dbt', 'run', '--profiles-dir',\n  \"ops\"])", false),
            ("subprocess.run(['dbt', 'run'], env={'DBT_PROFILES_DIR': 'ops'})", false),
            ("os.environ['DBT_PROFILES_DIR'] = 'ops'", false),
            ("subprocess.run(\"echo 'now' && dbt run --profiles-dir ops\", shell=True)", false),
        ] {
            let files = told(code, is_shell).concat();
            assert!(files.len() == 1 && files[0].ends_with("ops/profiles.yml"), "{code}: {files:?}");
        }
        let two = "dbt seed --profiles-dir ops; dbt run --profiles-dir \"ops two\"";
        assert_eq!(told(two, true), [["ops/profiles.yml"], ["ops two/profiles.yml"]]);
        let reads = "echo \"$DBT_PROFILES_DIR\" ${DBT_PROFILES_DIR:-tools} && dbt run --profiles-dir ops";
        assert_eq!(told(reads, true), [["ops/profiles.yml"]]);
        assert_eq!(given("--profiles-dir", " ${HOME}/.dbt --quiet", true), Some("${HOME}/.dbt"));
        // Nobody can tell what these say.
        for (code, is_shell) in [
            ("dbt build --profiles-dir $OPS", true),
            ("dbt build --profiles-dir ops/$NOW", true),
            ("dbt build --profiles-dir ops,tools", true),
            ("dbt build --profiles-dir ops]", true),
            ("dbt build --profiles-dir 'ops'$NOW", true),
            ("dbt build --profiles-dir \"\"", true),
            ("DBT_PROFILES_DIR= ops", true),
            ("unset DBT_PROFILES_DIR\nops", true),
            ("env -u DBT_PROFILES_DIR ops", true),
            ("dbtRunner().invoke(['run'], profiles_dir=ops)", false),
            ("os.environ.pop('DBT_PROFILES_DIR')\nops()", false),
            ("spawn('dbt', ['run'], {env: {DBT_PROFILES_DIR: ops}})", false),
            ("os.system('dbt run --profiles-dir ops' + more)", false),
            ("os.system('dbt run --profiles-dir ops{}'.format(more))", false),
        ] {
            assert_eq!(told(code, is_shell), [Vec::<String>::new()], "{code}");
        }
        assert_eq!(told("# dbt build --profiles-dir ops", true), Vec::<Vec<String>>::new());

        // A folder counts from where dbt starts. That's certain for some commands, and it can be anywhere for all other code.
        assert_eq!(told("cd tools && dbt build --project-dir ../transform --profiles-dir .", true), [["tools/profiles.yml"]]);
        let all = ["ops/profiles.yml", "ops two/profiles.yml", "tools/profiles.yml"];
        assert_eq!(told("subprocess.run(['dbt', 'run', '--profiles-dir', '.'], cwd=place)", false), [all]);
        for code in ["cd \"$PLACE\" &&", "test -d x && cd tools;", "cd\ttools;", "set -e\ncd\n", "env -Ctools", "pushd tools;"] {
            assert_eq!(told(&format!("{code} dbt run --profiles-dir ."), true), [all], "{code}");
        }
        // The shell also does what's in here, unless it's just the usual script of a venv.
        for code in [". ./setup.sh && dbt run --profiles-dir .", "if true; then source setup.sh; fi; dbt run --profiles-dir ."] {
            assert_eq!(told(code, true), [all], "{code}");
        }
        for code in ["source .venv/bin/activate && dbt run --profiles-dir .", "dbt source freshness --profiles-dir . --select x"] {
            assert_eq!(told(&format!("cd tools && {code}"), true), [["tools/profiles.yml"]], "{code}");
        }
        let far = tempfile::tempdir().unwrap();
        fs::write(far.path().join("profiles.yml"), "").unwrap();
        let code = format!("subprocess.run(['dbt', 'run', '--profiles-dir', '.'], cwd='{}')", far.path().display());
        assert_eq!(told(&code, false)[0].len(), 4);
        // It can also be around this one.
        let inner = far.path().join("shop");
        fs::create_dir(&inner).unwrap();
        for (place, count) in [("'..'", 1), ("HERE.parent", 1), ("HERE", 0)] {
            let code = format!("subprocess.run(['dbt', 'run', '--profiles-dir', '.'], cwd={place})");
            let found = find(&inner, &[program("make", "#", true), program(&code, "#", false)], &Settings::read(&inner));
            assert_eq!(found.told[0].1.len(), count, "{place}");
        }
        let starts_at_home = |code: &str| places(root, &[program(code, "#", true)]).contains(&std::env::home_dir().unwrap());
        assert!(starts_at_home("cd ~ && dbt run --profiles-dir .") && starts_at_home("cd \"$HOME\"; dbt run --profiles-dir ."));
        assert!(!starts_at_home("cd \"$PLACE\" && dbt run --profiles-dir ."));

        // Whatever is in the home folder of whoever runs this test.
        let home = profile_file(Path::new("/nowhere"));
        let at_home = |more: &[&str]| {
            let home = home.iter().map(|file| file.display().to_string());
            Some(more.iter().map(|file| file.to_string()).chain(home).collect::<BTreeSet<_>>())
        };
        let usual = |code: &str, is_shell: bool| Some(short(&look(code, is_shell).usual?).into_iter().collect::<BTreeSet<_>>());
        let only = |file: &str| Some(BTreeSet::from([file.to_string()]));
        for code in [
            "dbt deps",
            "dbt build --profiles-dir ops",
            "export DBT_PROFILES_DIR=ops; dbt seed; dbt run",
            "export DBT_PROFILES_DIR=ops; dbt seed --profiles-dir tools; dbt run",
            "WHERE='--profiles-dir ops'; dbt run $WHERE",
        ] {
            assert_eq!(usual(code, true), None, "{code}");
        }
        // One command doesn't get what another one is told.
        for code in
            ["dbt seed --profiles-dir ops && dbt run", "DBT_PROFILES_DIR=ops dbt parse && dbt run", "dbt build --project-dir transform"]
        {
            assert_eq!(usual(code, true), at_home(&[]), "{code}");
        }
        make("transform/profiles.yml", "");
        assert_eq!(usual("cd transform && dbt parse", true), only("transform/profiles.yml"));
        assert_eq!(usual("subprocess.run(['dbt', 'run'], cwd=HERE / 'transform')", false), only("transform/profiles.yml"));
        assert_eq!(usual("cd tools && dbt build --project-dir ../transform", true), only("tools/profiles.yml"));
        // Nobody can see where this goes, so it can be any project.
        assert_eq!(usual("cd $1 && dbt run", true), at_home(&["transform/profiles.yml"]));
        // With --project-dir, it can also be a folder without one.
        let two = ["tools/profiles.yml", "transform/profiles.yml"];
        assert_eq!(usual("os.system('cd tools && dbt build --project-dir ../transform')", false), at_home(&two));
        assert_eq!(usual("cd $1 && dbt run --project-dir $2", true), at_home(&[&all[..], &two[1..]].concat()));
        make(".env", "DBT_ENGINE_PROFILES_DIR=\nDBT_PROFILES_DIR=ops");
        assert_eq!(usual("dbt run", true), only("ops/profiles.yml"));
        // It's the same file, wherever that starts.
        make(".env", "DBT_PROFILES_DIR=../ops");
        assert_eq!(usual("subprocess.run(['dbt', 'run'], cwd=place)", false), only("ops/profiles.yml"));
    }
}
