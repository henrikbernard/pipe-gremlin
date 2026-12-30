//! Runs a command of someone's own, in a way that can always be stopped.

use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;

use crate::{floor::Shift, warehouse::lock};

/// This much of what a command says is kept: the end of it.
const KEPT: usize = 64 << 10;

/// Gets every line as soon as it's there. The answer is what people get to see of it.
pub type Ear = Box<dyn Fn(&str) -> Option<String> + Send>;

/// What a command says, also while it's still running.
#[derive(Clone, Default)]
pub struct Output(Arc<Mutex<Tail>>);

#[derive(Default)]
struct Tail {
    bytes: VecDeque<u8>,
    cut: bool,
    ear: Option<Ear>,
    /// A line that isn't finished yet, for the ear.
    part: Vec<u8>,
}

impl Tail {
    fn keep(&mut self, bytes: &[u8]) {
        self.bytes.extend(bytes);
        let extra = self.bytes.len().saturating_sub(KEPT);
        if extra > 0 {
            self.bytes.drain(..extra);
            self.cut = true;
        }
    }

    fn hear(&mut self, line: &[u8]) {
        let shown = self.ear.as_ref().and_then(|ear| ear(&String::from_utf8_lossy(line)));
        shown.into_iter().for_each(|text| self.keep(format!("{text}\n").as_bytes()));
    }
}

impl Output {
    /// For a program that writes for other programs.
    pub fn listen(&self, ear: Ear) {
        lock(&self.0).ear = Some(ear);
    }

    /// Nothing else is coming, so nobody has to listen any more.
    pub fn close(&self) {
        let mut tail = lock(&self.0);
        let part = std::mem::take(&mut tail.part);
        if !part.is_empty() {
            tail.hear(&part);
        }
        tail.ear = None;
    }

    /// Adds something that Gremlin says itself.
    pub fn say(&self, line: &str) {
        lock(&self.0).keep(format!("{line}\n").as_bytes());
    }

    fn add(&self, bytes: &[u8]) {
        let mut tail = lock(&self.0);
        if tail.ear.is_some() {
            tail.part.extend(bytes);
            while let Some(end) = tail.part.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = tail.part.drain(..=end).collect();
                tail.hear(&line[..end]);
            }
            return;
        }
        tail.keep(bytes);
    }

    /// Without colours, and of a line that was written over again and again only the last version.
    pub fn text(&self) -> String {
        let (bytes, cut) = {
            let tail = lock(&self.0);
            (tail.bytes.iter().copied().collect::<Vec<u8>>(), tail.cut)
        };
        let text = plain(&String::from_utf8_lossy(&bytes));
        let last = |line: &str| line.trim_end_matches('\r').rsplit('\r').next().unwrap_or_default().trim_end().to_string();
        let lines: Vec<String> = text.lines().skip(usize::from(cut)).map(last).collect();
        let start = if cut { "…\n" } else { "" };
        format!("{start}{}", lines.join("\n")).trim_end().into()
    }

    /// The last lines, which is where a program says what went wrong.
    pub fn end(&self, lines: usize) -> String {
        let text = self.text();
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }
}

/// Leaves out what only means something to a terminal.
fn plain(text: &str) -> String {
    let (mut plain, mut chars) = (String::with_capacity(text.len()), text.chars().peekable());
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // Colours and the like end with a letter.
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // A title or a link ends with a bell or a backslash.
                Some(']') => while chars.next().is_some_and(|c| !matches!(c, '\u{7}' | '\\')) {},
                _ => {}
            },
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => {}
            c => plain.push(c),
        }
    }
    plain
}

/// The settings for a command. Without a value, it doesn't get to see that one at all.
pub type Surroundings = BTreeMap<String, Option<String>>;

/// Runs a command and waits for it, but no longer than this. The answer says how it ended, if that wasn't well.
#[cfg(unix)]
pub fn run(
    command: &str,
    folder: &Path,
    settings: &Surroundings,
    output: &Output,
    shift: &Shift,
    limit: Option<Duration>,
) -> Result<Option<String>> {
    use std::{
        io::{ErrorKind, Read, pipe},
        os::unix::process::{CommandExt, ExitStatusExt},
        process::{Command, Stdio},
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::Instant,
    };

    use anyhow::Context;
    use rustix::{
        io::Errno,
        process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, test_kill_process_group, waitid},
    };

    /// So long a command gets to clean up after itself.
    const GRACE: Duration = Duration::from_secs(5);

    /// A command with everything that it started.
    struct Group {
        /// None once it's gone, because then the number can belong to someone else.
        pid: Mutex<Option<Pid>>,
        asked: Mutex<Option<Instant>>,
    }

    impl Group {
        fn halt(&self) {
            // Held until the end, so the number can't become someone else's meanwhile.
            let pid = lock(&self.pid);
            let Some(pid) = *pid else { return };
            let mut asked = lock(&self.asked);
            let signal = match *asked {
                None => Signal::TERM,
                Some(since) if since.elapsed() > GRACE => Signal::KILL,
                Some(_) => return,
            };
            asked.get_or_insert_with(Instant::now);
            let _ = kill_process_group(pid, signal);
        }
    }

    // One pipe for both, so that everything stays in the order in which it was said.
    let (mut reader, writer) = pipe()?;
    let mut order = Command::new("sh");
    order.args(["-e", "-c", command]).current_dir(folder).stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer).process_group(0);
    for (name, value) in settings {
        match value {
            Some(value) => order.env(name, value),
            None => order.env_remove(name),
        };
    }
    let mut child = order.spawn().context("Can't start sh")?;
    // It holds on to our end of the pipe.
    drop(order);
    let pid = Pid::from_child(&child);
    let group = Arc::new(Group { pid: Mutex::new(Some(pid)), asked: Mutex::default() });
    let halting = group.clone();
    shift.on_stop(vec![Box::new(move || halting.halt())]);
    let late = Arc::new(AtomicBool::new(false));
    if let Some(limit) = limit {
        let (group, late, since) = (group.clone(), late.clone(), Instant::now());
        thread::spawn(move || {
            while lock(&group.pid).is_some() {
                if since.elapsed() > limit {
                    // First, because it can be gone right after this.
                    late.store(true, Ordering::SeqCst);
                    group.halt();
                }
                thread::sleep(Duration::from_millis(30));
            }
        });
    }

    let output = output.clone();
    let listening = thread::spawn(move || {
        let mut part = [0; 8192];
        loop {
            match reader.read(&mut part) {
                Ok(0) => break,
                Ok(n) => output.add(&part[..n]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    // Waits without letting go of its number yet.
    while let Err(Errno::INTR) = waitid(WaitId::Pid(pid), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT) {}
    let left = lock(&group.pid).take();
    let asked = *lock(&group.asked);
    // Whatever it left running in the background would go on writing while we look at what it did.
    let end = || left.map(|pid| kill_process_group(pid, Signal::KILL));
    let status = match asked {
        None => {
            end();
            child.wait()?
        }
        // The shell can be gone while a program in it is still cleaning up. It gets as much time as the shell
        // would. As long as something is left in the group, nobody else can get its number.
        Some(since) => {
            let status = child.wait()?;
            let alive = || left.is_some_and(|pid| test_kill_process_group(pid).is_ok());
            while alive() && since.elapsed() < GRACE {
                thread::sleep(Duration::from_millis(5));
            }
            if alive() {
                end();
            }
            status
        }
    };
    shift.on_stop(Vec::new());
    // Something that left the group can still hold on to the pipe. Nobody waits for that.
    let since = Instant::now();
    while !listening.is_finished() && since.elapsed() < Duration::from_secs(1) {
        thread::sleep(Duration::from_millis(2));
    }
    if let Some(limit) = limit.filter(|_| asked.is_some() && late.load(Ordering::SeqCst)) {
        return Ok(Some(format!("It was still running after {} seconds, so Gremlin stopped it.", limit.as_secs_f32().round())));
    }
    Ok(match (status.success(), status.code(), status.signal()) {
        (true, ..) => None,
        (_, Some(code), _) => Some(format!("The command ended with code {code}.")),
        (_, _, Some(9)) => Some("Something ended the command (signal 9). That often means that there wasn't enough memory.".into()),
        (_, _, signal) => Some(format!("Something ended the command (signal {}).", signal.unwrap_or(0))),
    })
}

#[cfg(not(unix))]
pub fn run(_: &str, _: &Path, _: &Surroundings, _: &Output, _: &Shift, _: Option<Duration>) -> Result<Option<String>> {
    anyhow::bail!("Gremlin can only run your own code on Linux and macOS")
}

#[cfg(all(test, unix))]
mod tests {
    use std::{thread, time::Instant};

    use super::*;
    use crate::floor::{Purpose, Shifts};

    fn say(command: &str) -> (Option<String>, String) {
        let (output, shift) = (Output::default(), Shifts::default().start(Purpose::Workshop).unwrap());
        let settings = [("GIVEN".to_string(), Some("here".to_string())), ("HOME".to_string(), None)].into();
        let ending = run(command, Path::new("/"), &settings, &output, &shift, None).unwrap();
        (ending, output.text())
    }

    #[test]
    fn has_only_so_much_time() {
        let (output, shift, start) = (Output::default(), Shifts::default().start(Purpose::Workshop).unwrap(), Instant::now());
        let within = |command: &str, limit| run(command, Path::new("/"), &BTreeMap::new(), &output, &shift, Some(limit)).unwrap();
        // Also when it says that everything went well.
        let late = within("trap 'exit 0' TERM; echo hi; sleep 60 & wait", Duration::from_secs(1));
        assert_eq!((late.as_deref(), output.text().as_str()), (Some("It was still running after 1 seconds, so Gremlin stopped it."), "hi"));
        assert_eq!(within("true", Duration::from_secs(60)), None);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn hears_everything_in_order() {
        assert_eq!(say("echo one; echo two >&2; echo $GIVEN $HOME three; pwd"), (None, "one\ntwo\nhere three\n/".into()));
        assert_eq!(say("printf '10%%\\r50%%\\r100%%\\n\\033[31mred\\033[0m'").1, "100%\nred");
    }

    #[test]
    fn stops_at_the_first_line_that_fails() {
        assert_eq!(say("echo one\nfalse\necho two"), (Some("The command ended with code 1.".into()), "one".into()));
        assert_eq!(say("kill -9 $$").0.unwrap().split('.').next(), Some("Something ended the command (signal 9)"));
    }

    #[test]
    fn keeps_only_the_end() {
        let (_, text) = say("seq 1 40000");
        assert!(text.starts_with("…\n") && text.ends_with("\n40000") && text.len() <= KEPT + 8);
        assert!(text.lines().skip(1).all(|line| line.parse::<u32>().is_ok_and(|n| n > 20_000)));
    }

    #[test]
    fn leaves_nothing_running() {
        let start = Instant::now();
        assert_eq!(say("sleep 60 & echo done"), (None, "done".into()));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn can_be_stopped() {
        let shifts = Shifts::default();
        let shift = shifts.start(Purpose::Workshop).unwrap();
        let output = Output::default();
        let start = Instant::now();
        thread::scope(|scope| {
            let work = scope.spawn(|| {
                let ending = run(
                    // The program in the background says hi itself. While the shell is still starting it, it can miss the signal.
                    "(trap 'sleep 0.2; echo bye; exit' TERM; sh -c 'echo hi; exec sleep 60' & wait); echo never",
                    Path::new("/"),
                    &BTreeMap::new(),
                    &output,
                    &shift,
                    None,
                );
                drop(shift);
                ending
            });
            while output.text().is_empty() {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(shifts.stop());
            work.join().unwrap().unwrap();
        });
        assert_eq!(output.text(), "hi\nbye");
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
