//! `run_python`: one script, run to its end.
//!
//! The rules:
//!
//! 1. **A script is the call's own `code`, or a `file` the agent
//!    kept.** One or the other. A file is named by its path within
//!    the agent's files.
//! 2. **Every run has a time limit**, which the call states:
//!    [`LONGEST`] seconds at most. A script that reaches it is ended,
//!    with everything it started, and the answer says so.
//! 3. **A script runs shut in**: see [`confine`](crate::confine). It
//!    starts in the agent's files, and may write there, in a folder
//!    for what is temporary that goes with the run, and nowhere else.
//! 4. **It reaches the agent's tools through the bridge**, which is
//!    its input and its output as it is born: see
//!    [`bridge`](crate::bridge). What it prints and what it writes of
//!    its errors are one stream, its output, in the order written.
//! 5. **The output is answered by its two ends.** The first [`HEAD`]
//!    bytes and the last [`TAIL`] are kept, and the answer says how
//!    much of the middle is not.
//! 6. **A script that fails is an answer**, with its exit code and
//!    what it wrote: of one that a signal ended, 128 and the signal's
//!    number. Only a script that could not be run at all is an error.
//! 7. **The files are saved when the script has ended**, with nothing
//!    of it left running, and the answer says what changed: see
//!    [`files`](crate::files). Where they cannot be saved the answer
//!    says so, with everything else it has to say.
//! 8. **A call that goes away ends its script**, and whoever waits for
//!    the script to be gone still waits: the next is not begun under
//!    it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio::io::AsyncReadExt as _;
use tokio::sync::oneshot;

use crate::bridge::{self, Answers};
use crate::confine::Order;
use crate::files::{self, Changes, Known};
use crate::pip::Paths;

/// The longest a script may run, in seconds: rule 2.
pub const LONGEST: u64 = 3600;

/// How much of the start of the output is answered, in bytes: rule 5.
pub const HEAD: usize = 10_000;

/// How much of its end.
pub const TAIL: usize = 20_000;

/// How many paths of each kind of change are answered.
const LISTED: usize = 200;

/// How large a file a script may make, in bytes.
const LARGEST_FILE: u64 = 256 * 1024 * 1024;

/// `run_python`'s parameters.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Run {
    /// The script, as Python source. This or `file`, and not both.
    #[serde(default)]
    pub code: Option<String>,
    /// The script, as the path of a file among the agent's files, as
    /// `tools/report.py`. This or `code`, and not both.
    #[serde(default)]
    pub file: Option<String>,
    /// The script's arguments: what it finds as `sys.argv[1:]`.
    #[serde(default)]
    pub arguments: Vec<String>,
    /// How long the script may run, in seconds: 1 to 3600. One that
    /// reaches it is ended, and the answer says `timed_out`.
    pub timeout_seconds: u64,
}

/// A script's output, as it is kept: rule 5.
#[derive(Debug, Default)]
struct Output {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    bytes: u64,
}

impl Output {
    /// Take what was written next.
    fn take(&mut self, mut written: &[u8]) {
        self.bytes += written.len() as u64;
        let first = written.len().min(HEAD - self.head.len());
        self.head.extend_from_slice(&written[..first]);
        written = &written[first..];
        if written.len() >= TAIL {
            self.tail.clear();
            written = &written[written.len() - TAIL..];
        }
        let over = (self.tail.len() + written.len()).saturating_sub(TAIL);
        self.tail.drain(..over);
        self.tail.extend(written);
    }

    /// The output, as text, and how many bytes of its middle are not
    /// in it.
    fn said(&self) -> (String, u64) {
        let cut = self.bytes - (self.head.len() + self.tail.len()) as u64;
        let (head, tail) = (String::from_utf8_lossy(&self.head), String::from_utf8_lossy(&self.tail.iter().copied().collect::<Vec<u8>>()).into_owned());
        match cut {
            0 => (format!("{head}{tail}"), 0),
            cut => (format!("{head}\n[... {cut} bytes of the output are not here: it is {} bytes in all ...]\n{tail}", self.bytes), cut),
        }
    }
}

/// How a script ended.
#[derive(Debug, Clone, PartialEq)]
pub struct Ran {
    /// Its exit code; nothing where it reached its time limit.
    pub exit_code: Option<i32>,
    /// Whether it reached its time limit.
    pub timed_out: bool,
    /// What it wrote.
    pub output: String,
    /// How many bytes of the middle of that are not in it.
    pub cut: u64,
    /// How long it ran, in seconds.
    pub seconds: f64,
}

/// What numbers the folders of the runs.
static NUMBERED: AtomicU64 = AtomicU64::new(0);

/// The file `path` names among the agent's files at `root`: rule 1.
fn kept(root: &Path, path: &str) -> Result<PathBuf, String> {
    let named = path.trim();
    let parts: Vec<&str> = named.split('/').collect();
    if named.is_empty() || parts.iter().any(|part| part.is_empty() || matches!(*part, "." | "..") || part.contains(['\\', ':', '\0'])) {
        return Err(format!("{path:?} names no file among the agent's files: a `file` is a path within them, as `tools/report.py`"));
    }
    let at = parts.iter().fold(root.to_path_buf(), |at, part| at.join(part));
    match std::fs::symlink_metadata(&at) {
        Ok(found) if found.is_file() => Ok(at),
        Ok(_) => Err(format!("{named} is no file: a script is run from a file")),
        Err(_) => Err(format!("there is no file {named} among the agent's files: a script that ran before saves one, by writing it")),
    }
}

/// The order a script is run by, and the folder made for the run:
/// rules 1 and 3.
async fn ordered(paths: &Paths, parameters: &Run) -> Result<(PathBuf, Order), String> {
    if !(1..=LONGEST).contains(&parameters.timeout_seconds) {
        return Err(format!("`timeout_seconds` is how long the script may run, from 1 to {LONGEST}, and {} is not that", parameters.timeout_seconds));
    }
    let files = paths.files();
    let folder = paths.home.join("run").join(format!("{}-{}", std::process::id(), NUMBERED.fetch_add(1, Ordering::Relaxed)));
    let temporary = folder.join("tmp");
    let unmade = |error: std::io::Error| format!("{} could not be made: {error}", folder.display());
    // Rule 1.
    let script = match (&parameters.code, &parameters.file) {
        (Some(code), None) => {
            tokio::fs::create_dir_all(&temporary).await.map_err(unmade)?;
            let script = folder.join("script.py");
            tokio::fs::write(&script, code).await.map_err(unmade)?;
            script
        }
        (None, Some(file)) => {
            let script = kept(&files, file)?;
            tokio::fs::create_dir_all(&temporary).await.map_err(unmade)?;
            script
        }
        _ => return Err("a script is `code`, its source, or `file`, the path of one among the agent's files: one of them, and not both".to_string()),
    };
    let account = paths.account;
    #[cfg(unix)]
    if let Some((user, group)) = account {
        std::os::unix::fs::chown(&temporary, Some(user), Some(group)).map_err(unmade)?;
    }
    let text = |path: &Path| path.display().to_string();
    let interpreter = paths.interpreter();
    let mut arguments: Vec<String> = ["-I", "-B", "-u", "-X", "utf8"].iter().map(|flag| flag.to_string()).collect();
    arguments.extend([text(&paths.library.join("run.py")), text(&script)]);
    arguments.extend(parameters.arguments.iter().cloned());
    // What it may run: the Python the environment's is, and what loads it.
    let mut execute = vec![tokio::fs::canonicalize(&interpreter).await.map_err(|error| format!("the environment has no Python at {}: {error}", interpreter.display()))?];
    let loader = PathBuf::from(format!("/lib/ld-musl-{}.so.1", std::env::consts::ARCH));
    if loader.exists() {
        execute.push(loader);
    }
    let order = Order {
        program: interpreter,
        arguments,
        environment: [("HOME", text(&files)), ("TMPDIR", text(&temporary)), ("PATH", "/usr/bin".to_string()), ("USER", "script".to_string()), ("LOGNAME", "script".to_string()), ("LANG", "C.UTF-8".to_string())].into_iter().map(|(name, value)| (name.to_string(), value)).collect(),
        directory: files.clone(),
        account: account.unwrap_or_default(),
        read: [PathBuf::from("/usr/lib"), PathBuf::from("/lib"), paths.environment(), paths.library.clone(), folder.clone()].into_iter().filter(|path| path.exists()).collect(),
        execute,
        write: vec![files, temporary, PathBuf::from("/dev/shm")],
        largest_file: LARGEST_FILE,
    };
    Ok((folder, order))
}

/// The command that runs `order`: the launcher, which shuts the script
/// in. Rule 3.
#[cfg(target_os = "linux")]
fn command(paths: &Paths, order: &Order) -> Result<tokio::process::Command, String> {
    let mut command = tokio::process::Command::new(&paths.launcher);
    command.arg("--launch").arg(serde_json::to_string(order).map_err(|error| error.to_string())?);
    Ok(command)
}

/// Where nothing can shut a script in, which is nowhere the tool is
/// run: the script's Python as it is, for this program's own tests.
#[cfg(not(target_os = "linux"))]
fn command(paths: &Paths, order: &Order) -> Result<tokio::process::Command, String> {
    // No launcher is run here.
    let _ = &paths.launcher;
    let mut command = tokio::process::Command::new(&order.program);
    command.args(&order.arguments).envs(order.environment.iter().map(|(name, value)| (name, value))).current_dir(&order.directory);
    Ok(command)
}

/// Tell the launcher to end its script: rule 2. It ends once every
/// process of the script has.
fn end(script: &mut tokio::process::Child) {
    #[cfg(target_os = "linux")]
    if let Some(launcher) = script.id() {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(launcher as i32), nix::sys::signal::Signal::SIGTERM);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = script.start_kill();
}

/// End whatever is left of a script whose launcher was itself killed, and
/// so did not. Of every other nothing is left.
async fn rest_ended(paths: &Paths, ended: &std::process::ExitStatus) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if let (None, Some((user, _))) = (ended.code(), paths.account) {
        let unended = |why: String| format!("what the script left running could not be ended: {why}");
        let told = tokio::process::Command::new(&paths.launcher).arg("--end").arg(user.to_string()).output().await.map_err(|error| unended(error.to_string()))?;
        if !told.status.success() {
            return Err(unended(String::from_utf8_lossy(&told.stderr).trim().to_string()));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (paths, ended);
    Ok(())
}

/// What the scripts' account left in the folder every process may
/// write in, removed: what is there is memory, and is not to outlive
/// the run.
async fn swept(account: Option<(u32, u32)>) {
    #[cfg(target_os = "linux")]
    if let (Some((user, _)), Ok(mut left)) = (account, tokio::fs::read_dir("/dev/shm").await) {
        use std::os::unix::fs::MetadataExt as _;
        while let Ok(Some(entry)) = left.next_entry().await {
            let Ok(found) = tokio::fs::symlink_metadata(entry.path()).await else { continue };
            if found.uid() != user {
                continue;
            }
            match found.is_dir() {
                true => drop(tokio::fs::remove_dir_all(entry.path()).await),
                false => drop(tokio::fs::remove_file(entry.path()).await),
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = account;
}

/// Run one script to its end: rules 1 to 6 and 8. `held` is whatever
/// says a script is running, and is let go only once nothing of the
/// script is: when it has ended, or, where the caller goes away, when
/// it has been ended.
pub async fn run<A: Answers>(paths: &Paths, answers: Arc<A>, parameters: &Run, held: impl Send + 'static) -> Result<Ran, String> {
    let (folder, order) = ordered(paths, parameters).await?;
    let (limit, account) = (Duration::from_secs(parameters.timeout_seconds), paths.account);
    let mut command = match command(paths, &order) {
        Ok(command) => command,
        Err(why) => {
            let _ = tokio::fs::remove_dir_all(&folder).await;
            return Err(why);
        }
    };
    let spawned = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn();
    let mut script = match spawned {
        Ok(script) => script,
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&folder).await;
            return Err(format!("the script could not be run: {error}"));
        }
    };
    // Rule 8: the script is waited for by a task of its own, which a
    // caller that goes away tells to end it.
    let (stay, gone) = oneshot::channel::<()>();
    let paths = paths.clone();
    let waited = tokio::spawn(async move {
        let began = Instant::now();
        // Rule 4.
        let (asks, answered, mut written) = (script.stdout.take(), script.stdin.take(), script.stderr.take());
        let served = tokio::spawn(async move {
            if let (Some(asks), Some(answered)) = (asks, answered) {
                bridge::serve(answers, asks, answered).await;
            }
        });
        let read = tokio::spawn(async move {
            let mut output = Output::default();
            let Some(mut written) = written.take() else { return output };
            let mut piece = vec![0; 64 * 1024];
            while let Ok(read) = written.read(&mut piece).await {
                if read == 0 {
                    break;
                }
                output.take(&piece[..read]);
            }
            output
        });
        // Rule 2, and rule 8.
        let ended = tokio::select! {
            ended = script.wait() => Some(ended),
            () = tokio::time::sleep(limit) => None,
            _ = gone => None,
        };
        let (timed_out, ended) = match ended {
            Some(ended) => (false, ended),
            None => {
                end(&mut script);
                (true, script.wait().await)
            }
        };
        let seconds = began.elapsed().as_secs_f64();
        let ended = ended.map_err(|error| format!("the script could not be waited for: {error}"))?;
        rest_ended(&paths, &ended).await?;
        // Its pipes are at their end, since nothing of it is left.
        let output = read.await.unwrap_or_default();
        let _ = served.await;
        swept(account).await;
        let _ = tokio::fs::remove_dir_all(&folder).await;
        drop(held);
        let (output, cut) = output.said();
        let code = ended.code();
        // A launcher that could not shut the script in did not run it.
        if code == Some(crate::UNCONFINED) && output.contains("the script was not run, because it could not be confined") {
            return Err(output.trim().to_string());
        }
        Ok(Ran { exit_code: if timed_out { None } else { Some(code.unwrap_or(-1)) }, timed_out, output, cut, seconds })
    });
    let ran = waited.await;
    drop(stay);
    ran.map_err(|error| format!("the script's run was lost: {error}"))?
}

/// The paths of one kind of change, as far as they are listed.
fn listed(paths: &[String]) -> Value {
    json!(paths.iter().take(LISTED).collect::<Vec<_>>())
}

/// What `run_python` answers: rules 5 to 7.
fn answered(ran: &Ran, saved: Result<Changes, String>) -> Value {
    let mut answer = Map::new();
    match ran.timed_out {
        true => answer.insert("timed_out".to_string(), json!(true)),
        false => answer.insert("exit_code".to_string(), json!(ran.exit_code)),
    };
    answer.insert("output".to_string(), json!(ran.output));
    if ran.cut > 0 {
        answer.insert("output_cut_bytes".to_string(), json!(ran.cut));
    }
    answer.insert("seconds".to_string(), json!((ran.seconds * 1000.0).round() / 1000.0));
    match saved {
        Ok(changes) => {
            let mut files = Map::new();
            for (kind, paths) in [("added", &changes.added), ("changed", &changes.changed), ("removed", &changes.removed)] {
                files.insert(kind.to_string(), listed(paths));
                if paths.len() > LISTED {
                    files.insert(format!("{kind}_in_all"), json!(paths.len()));
                }
            }
            answer.insert("files".to_string(), Value::Object(files));
        }
        Err(why) => {
            answer.insert("files_not_kept".to_string(), json!(format!("what this run changed in the agent's files is not kept, and is lost when this tool next starts: {why}")));
        }
    }
    Value::Object(answer)
}

/// `run_python`: run the script, save the agent's files, and answer.
/// Rules 1 to 8. `known` is the files as they are kept, held by the
/// caller for as long as this runs.
pub async fn script<A: Answers>(paths: &Paths, instance: &PgPool, known: &mut Known, answers: Arc<A>, parameters: Run, held: impl Send + 'static) -> Result<Value, String> {
    let ran = run(paths, answers, &parameters, held).await?;
    // Rule 7.
    let saved = files::save(instance, &paths.files(), known).await;
    Ok(answered(&ran, saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::fake::Fake;

    /// An answer's output, with a line ended as it is everywhere but
    /// on Windows.
    fn said(answer: &Value) -> String {
        answer["output"].as_str().unwrap_or_default().replace("\r\n", "\n")
    }

    #[test]
    fn the_parameters_are_read() {
        let run: Run = serde_json::from_value(json!({ "code": "print(1)", "timeout_seconds": 60 })).expect("a run");
        assert!(run.arguments.is_empty() && run.file.is_none());
        assert!(serde_json::from_value::<Run>(json!({ "file": "a.py", "arguments": ["x", "y"], "timeout_seconds": 1 })).is_ok());
        // A run states its time limit, and nothing this does not take.
        assert!(serde_json::from_value::<Run>(json!({ "code": "print(1)" })).is_err());
        assert!(serde_json::from_value::<Run>(json!({ "code": "print(1)", "timeout_seconds": 60, "network": true })).is_err());
    }

    #[test]
    fn the_output_is_kept_by_its_two_ends() {
        let mut output = Output::default();
        output.take(b"hello ");
        output.take("wörld".as_bytes());
        assert_eq!(output.said(), ("hello wörld".to_string(), 0));
        // As much as is kept, whole.
        let mut output = Output::default();
        output.take(&vec![b'a'; HEAD]);
        output.take(&vec![b'b'; TAIL]);
        let (said, cut) = output.said();
        assert_eq!((said.len(), cut), (HEAD + TAIL, 0));
        // More, in pieces of every size: the two ends, and how much is between.
        for piece in [1, 7, 4096, TAIL - 1, TAIL, TAIL + 1, HEAD + TAIL + 5] {
            let mut output = Output::default();
            let whole: Vec<u8> = (0..HEAD + TAIL + 54_321).map(|at| b'a' + (at % 26) as u8).collect();
            for written in whole.chunks(piece) {
                output.take(written);
            }
            let (said, cut) = output.said();
            assert_eq!(cut, 54_321, "{piece}");
            assert!(said.starts_with(std::str::from_utf8(&whole[..HEAD]).expect("text")) && said.ends_with(std::str::from_utf8(&whole[whole.len() - TAIL..]).expect("text")), "{piece}");
            assert!(said.contains(&format!("[... 54321 bytes of the output are not here: it is {} bytes in all ...]", whole.len())), "{piece}");
        }
    }

    #[test]
    fn a_file_is_one_among_the_agents_files() {
        let root = std::env::temp_dir().join(format!("sorcerer-run-kept-{}", std::process::id()));
        std::fs::create_dir_all(root.join("tools")).expect("made");
        std::fs::write(root.join("tools").join("report.py"), "print(1)").expect("written");
        assert_eq!(kept(&root, " tools/report.py "), Ok(root.join("tools").join("report.py")));
        for wrong in ["", "tools", "tools/none.py", "../x.py", "tools/../tools/report.py", "/etc/passwd", "tools//report.py", "./tools/report.py", "tools\\report.py", "C:/x.py"] {
            assert!(kept(&root, wrong).is_err(), "{wrong:?}");
        }
        std::fs::remove_dir_all(&root).expect("removed");
    }

    #[test]
    fn an_answer_says_how_the_script_ended_and_what_it_changed() {
        let ran = Ran { exit_code: Some(3), timed_out: false, output: "out\n".to_string(), cut: 0, seconds: 1.23456 };
        let changes = Changes { added: vec!["a.txt".to_string()], changed: Vec::new(), removed: vec!["b.txt".to_string()] };
        assert_eq!(answered(&ran, Ok(changes)), json!({ "exit_code": 3, "output": "out\n", "seconds": 1.235, "files": { "added": ["a.txt"], "changed": [], "removed": ["b.txt"] } }));
        // One that reached its time limit has no exit code, and what is cut is said.
        let late = Ran { exit_code: None, timed_out: true, output: "x".to_string(), cut: 9, seconds: 2.0 };
        let many = Changes { added: (0..LISTED + 5).map(|at| format!("{at:04}")).collect(), ..Changes::default() };
        let answer = answered(&late, Ok(many));
        assert_eq!((answer["timed_out"].clone(), answer.get("exit_code"), answer["output_cut_bytes"].clone()), (json!(true), None, json!(9)));
        assert_eq!((answer["files"]["added"].as_array().map(Vec::len), answer["files"]["added_in_all"].clone()), (Some(LISTED), json!(LISTED + 5)));
        // Files that could not be saved are said, with the rest.
        let unsaved = answered(&ran, Err("the files are more than 10000 paths".to_string()));
        assert!(unsaved["files_not_kept"].as_str().is_some_and(|why| why.contains("more than 10000 paths")) && unsaved["exit_code"] == 3 && unsaved.get("files").is_none());
    }

    /// Where this is run by the Linux check, a script is shut in, and
    /// the launcher is what `SORCERER_TEST_CONFINED` names. What a
    /// script is started with is copied beside it, as the image has
    /// it: root's, and for all to read.
    fn paths(python: &str, home: &Path) -> Option<Paths> {
        let (source, library) = (PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/python")), home.join("library"));
        let (launcher, account) = match (cfg!(target_os = "linux"), std::env::var("SORCERER_TEST_CONFINED")) {
            (true, Ok(launcher)) => (PathBuf::from(launcher), Some(crate::state::ACCOUNT)),
            (true, Err(_)) => return None,
            (false, _) => (PathBuf::new(), None),
        };
        let _ = std::fs::remove_dir_all(home);
        std::fs::create_dir_all(library.join("sorcerer")).expect("a folder");
        for file in ["run.py", "sorcerer/__init__.py"] {
            std::fs::copy(source.join(file), library.join(file)).expect("copied");
        }
        Some(Paths { python: PathBuf::from(python), home: home.to_path_buf(), launcher, library, account })
    }

    /// The whole of a run, with a real Python and a real database, and
    /// on Linux shut in for real: run with `SORCERER_TEST_PYTHON` set
    /// to a Python and `SORCERER_TEST_POSTGRES` to the URL of a server
    /// whose `postgres` database may be used to make others. Without
    /// both, nothing is tested here.
    #[test]
    fn a_script_is_run_uses_its_agents_tools_and_keeps_its_files() {
        let (Ok(python), Ok(url)) = (std::env::var("SORCERER_TEST_PYTHON"), std::env::var("SORCERER_TEST_POSTGRES")) else { return };
        // Out of `/tmp`, which a script that is shut in may not read.
        let home = if cfg!(target_os = "linux") { PathBuf::from(format!("/sorcerer-test-run-{}", std::process::id())) } else { std::env::temp_dir().join(format!("sorcerer-run-{}", std::process::id())) };
        let Some(paths) = paths(&python, &home) else { return };
        tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime").block_on(async {
            let admin = PgPool::connect(&format!("{url}/postgres")).await.expect("the server");
            let name = format!("sorcerer_run_{}", std::process::id());
            sqlx::query(sqlx::AssertSqlSafe(format!("create database {name}"))).execute(&admin).await.expect("a database");
            let instance = PgPool::connect(&format!("{url}/{name}")).await.expect("a database");
            for statement in [crate::store::FILES, crate::store::FILE_CONTENTS, crate::store::FILE_PIECES] {
                sqlx::query(statement).execute(&instance).await.expect("a table");
            }
            crate::pip::make(&paths).await.expect("an environment");
            let mut known = files::restore(&instance, &paths.files(), paths.account).await.expect("restored");
            let run = |code: &str, timeout_seconds: u64| Run { code: Some(code.to_string()), timeout_seconds, ..Run::default() };

            // A script uses the agent's tools, takes its arguments, prints, and keeps a file.
            let first = script(
                &paths,
                &instance,
                &mut known,
                Arc::new(Fake),
                Run {
                    arguments: vec!["one".to_string(), "two words".to_string()],
                    ..run(
                        "import os, sys, sorcerer\n\
                         print([tool['name'] for tool in sorcerer.list_tools()])\n\
                         print(sorcerer.call_tool('echo', {'said': 'hello'}).text)\n\
                         print(sys.argv[1:], file=sys.stderr)\n\
                         os.makedirs('tools', exist_ok=True)\n\
                         open('tools/again.py', 'w').write('import sys\\nprint(\"again\", sys.argv[1:], open(\"note.txt\").read())\\n')\n\
                         open('note.txt', 'w').write('kept')\n\
                         print(os.path.basename(os.getcwd()), sys.stdin.read() == '')\n",
                        60,
                    )
                },
                (),
            )
            .await
            .expect("ran");
            assert_eq!(first["exit_code"], 0, "{first}");
            assert_eq!(said(&first), "['echo', 'fail']\necho\nhello\n['one', 'two words']\nfiles True\n", "{first}");
            assert_eq!(first["files"], json!({ "added": ["note.txt", "tools", "tools/again.py"], "changed": [], "removed": [] }));
            assert!(first["seconds"].as_f64().is_some_and(|seconds| seconds > 0.0));

            // A new container: the files are gone, restored, and a file among them is run.
            std::fs::remove_dir_all(paths.files()).expect("removed");
            let mut known = files::restore(&instance, &paths.files(), paths.account).await.expect("restored");
            let again = script(&paths, &instance, &mut known, Arc::new(Fake), Run { file: Some("tools/again.py".to_string()), arguments: vec!["x".to_string()], timeout_seconds: 60, ..Run::default() }, ()).await.expect("ran");
            assert_eq!((again["exit_code"].clone(), said(&again), again["files"]["added"].clone()), (json!(0), "again ['x'] kept\n".to_string(), json!([])), "{again}");

            // A script that fails is an answer: its own traceback, from its own first line, and its exit code.
            let failed = script(&paths, &instance, &mut known, Arc::new(Fake), run("import sorcerer\nsorcerer.call_tool('fail')\n", 60), ()).await.expect("ran");
            let wrote = said(&failed);
            assert_eq!(failed["exit_code"], 1, "{failed}");
            assert!(wrote.starts_with("Traceback (most recent call last):\n  File \"") && wrote.contains("script.py\", line 2, in <module>") && wrote.trim_end().ends_with("sorcerer.ToolError: it failed"), "{wrote}");
            assert!(!wrote.contains("runpy") && !wrote.contains("run.py"), "{wrote}");
            let left = script(&paths, &instance, &mut known, Arc::new(Fake), run("import sys\nsys.exit(7)\n", 60), ()).await.expect("ran");
            assert_eq!((left["exit_code"].clone(), left["output"].clone()), (json!(7), json!("")));

            // A script that reaches its time limit is ended, and what it wrote is answered.
            let began = Instant::now();
            let late = script(&paths, &instance, &mut known, Arc::new(Fake), run("import time\nprint('started')\nopen('partial.txt', 'w').write('x')\ntime.sleep(600)\n", 2), ()).await.expect("ran");
            assert_eq!((late["timed_out"].clone(), late.get("exit_code"), said(&late), late["files"]["added"].clone()), (json!(true), None, "started\n".to_string(), json!(["partial.txt"])), "{late}");
            assert!(began.elapsed() < Duration::from_secs(30), "{:?}", began.elapsed());

            // A long output is answered by its two ends.
            let long = script(&paths, &instance, &mut known, Arc::new(Fake), run("print('a' * 50000)\nprint('the end')\n", 60), ()).await.expect("ran");
            let ended = if cfg!(windows) { 2 } else { 1 };
            assert_eq!(long["output_cut_bytes"], 50_000 + 7 + 2 * ended - (HEAD + TAIL) as u64, "{long}");
            assert!(long["output"].as_str().is_some_and(|wrote| wrote.trim_end().ends_with("the end") && wrote.contains("bytes of the output are not here")));

            // What is no run is refused before anything is run.
            for wrong in [Run { timeout_seconds: 60, ..Run::default() }, Run { file: Some("x.py".to_string()), ..run("print(1)", 60) }, run("print(1)", 0), run("print(1)", LONGEST + 1), Run { file: Some("none.py".to_string()), timeout_seconds: 60, ..Run::default() }] {
                assert!(script(&paths, &instance, &mut known, Arc::new(Fake), wrong, ()).await.is_err());
            }
            // No run leaves its folder behind.
            assert!(std::fs::read_dir(home.join("run")).map(|left| left.count()).unwrap_or_default() == 0);

            // Shut in: the proxy's loopback is not there, the container's files are not read, a link is kept as a link, and what a script needs still works.
            #[cfg(target_os = "linux")]
            {
                let shut = script(
                    &paths,
                    &instance,
                    &mut known,
                    Arc::new(Fake),
                    run(
                        "import multiprocessing, os, socket, sorcerer, tempfile\n\
                         def refused(attempt):\n\
                         \x20   try:\n\
                         \x20       attempt()\n\
                         \x20   except OSError:\n\
                         \x20       return True\n\
                         def double(number):\n\
                         \x20   return number * 2\n\
                         if __name__ == '__main__':\n\
                         \x20   assert os.getuid() == 61234\n\
                         \x20   assert refused(lambda: socket.create_connection(('127.0.0.1', 5432), 2))\n\
                         \x20   assert refused(lambda: open('/etc/shadow').read())\n\
                         \x20   assert refused(lambda: open('/proc/1/environ').read())\n\
                         \x20   assert refused(lambda: open(os.path.join(os.path.dirname(os.__file__), '..', '..', 'bin', 'env')).read())\n\
                         \x20   assert refused(lambda: open('/tmp/x', 'w'))\n\
                         \x20   assert refused(lambda: open(os.path.join(os.path.dirname(sorcerer.__file__), 'x'), 'w'))\n\
                         \x20   assert refused(lambda: open(__file__, 'a'))\n\
                         \x20   assert os.system('id') != 0\n\
                         \x20   os.symlink('/etc/shadow', 'stolen')\n\
                         \x20   with tempfile.NamedTemporaryFile() as scratch:\n\
                         \x20       scratch.write(b'x')\n\
                         \x20   with multiprocessing.Pool(2) as pool:\n\
                         \x20       print(pool.map(double, [1, 2, 3]))\n\
                         \x20   print(sorcerer.call_tool('echo', {'said': 'in'}).text)\n",
                        120,
                    ),
                    (),
                )
                .await
                .expect("ran");
                assert_eq!((shut["exit_code"].clone(), said(&shut)), (json!(0), "[2, 4, 6]\necho\nin\n".to_string()), "{shut}");
                // Rule 5 of the files: the link is kept, and nothing it points at is.
                assert_eq!(shut["files"]["added"], json!(["stolen"]));
                let kept: Option<String> = sqlx::query_scalar("select target from files where path = 'stolen' and kind = 'link' and sha256 is null").fetch_one(&instance).await.expect("kept");
                assert_eq!(kept.as_deref(), Some("/etc/shadow"));
                // What `pip_install` installed is imported, shut in: run with `SORCERER_TEST_PIP` set as well, since it reaches the index.
                if std::env::var("SORCERER_TEST_PIP").is_ok() {
                    for statement in [crate::store::WHEELS, crate::store::PIECES, crate::store::REQUESTED, crate::store::INSTALLED] {
                        sqlx::query(statement).execute(&instance).await.expect("a table");
                    }
                    let work = crate::packages::Work { image: &instance, instance: &instance, paths: &paths };
                    crate::packages::install(&work, crate::packages::Install { packages: vec!["idna==3.7".to_string()], upgrade: false }).await.expect("installed");
                    let imported = script(&paths, &instance, &mut known, Arc::new(Fake), run("import idna, os
print(idna.__version__, idna.encode('ü.example'))
assert not os.access(os.path.dirname(idna.__file__), os.W_OK)
", 60), ()).await.expect("ran");
                    assert_eq!((imported["exit_code"].clone(), said(&imported)), (json!(0), "3.7 b'xn--tda.example'
".to_string()), "{imported}");
                }
                // What the account left where every process may write is swept after each.
                use std::os::unix::fs::MetadataExt as _;
                assert_eq!(std::fs::read_dir("/dev/shm").map(|left| left.flatten().filter(|entry| entry.metadata().is_ok_and(|found| found.uid() == crate::state::ACCOUNT.0)).count()).unwrap_or_default(), 0);
            }

            instance.close().await;
            let _ = sqlx::query(sqlx::AssertSqlSafe(format!("drop database {name} with (force)"))).execute(&admin).await;
            let _ = std::fs::remove_dir_all(&home);
        });
    }
}
