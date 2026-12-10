//! pip, run: what resolves, fetches, installs and removes packages.
//!
//! Sorcerer decides what an instance has, and pip does the work. pip
//! is the image's own, run by the image's Python, and it works on an
//! environment that is apart from that Python: a venv with no pip in
//! it, so that what is in it is what its agent installed and nothing
//! else.
//!
//! The rules:
//!
//! 1. **Wheels only.** Nothing is built from source: installing a
//!    wheel runs none of the package's code. A package with no wheel
//!    for this platform does not install, and pip's own words say so.
//! 2. **Nothing is installed from the index.** The index is asked what
//!    a requirement resolves to, and for the wheels. What is installed
//!    is installed from files this tool holds, with the index and
//!    pip's own dependency handling both turned off.
//! 3. **pip resolves against what is installed.** A version that is
//!    installed is kept unless a requirement needs another, so asking
//!    for one more package does not move the rest.
//! 4. **A run of pip has no deadline.** It runs to its end.
//! 5. **pip's failure is said in pip's words**: the end of what it
//!    wrote, which is where it says why.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;

use crate::requirement::normalized;

/// How much of what pip wrote is said of a failure, in bytes: rule 5.
const SAID: usize = 4000;

/// Where pip and the environment are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The Python that has pip: the image's own.
    pub python: PathBuf,
    /// The folder this tool works in: the environment, as `env`, and
    /// what is fetched for a moment, under `tmp`.
    pub home: PathBuf,
}

impl Default for Paths {
    /// The image's: `python3`, and `/sorcerer`. `SORCERER_PYTHON` and
    /// `SORCERER_HOME` name others.
    fn default() -> Self {
        let named = |variable: &str, otherwise: &str| std::env::var_os(variable).filter(|value| !value.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(otherwise));
        Paths { python: named("SORCERER_PYTHON", "python3"), home: named("SORCERER_HOME", "/sorcerer") }
    }
}

/// What numbers the folders made for a moment.
static NUMBERED: AtomicU64 = AtomicU64::new(0);

impl Paths {
    /// The environment.
    pub fn environment(&self) -> PathBuf {
        self.home.join("env")
    }

    /// The environment's Python: what pip is told to work on.
    pub fn interpreter(&self) -> PathBuf {
        if cfg!(windows) { self.environment().join("Scripts").join("python.exe") } else { self.environment().join("bin").join("python") }
    }

    /// A new, empty folder for a moment's files, named for what it is
    /// `for`.
    pub async fn scratch(&self, what: &str) -> Result<PathBuf, String> {
        let folder = self.home.join("tmp").join(format!("{what}-{}-{}", std::process::id(), NUMBERED.fetch_add(1, Ordering::Relaxed)));
        tokio::fs::create_dir_all(&folder).await.map_err(|error| format!("{} could not be made: {error}", folder.display()))?;
        Ok(folder)
    }
}

/// One wheel pip resolved a requirement to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// The package's normalized name.
    pub name: String,
    /// Its name as its metadata writes it.
    pub shown: String,
    /// Its version.
    pub version: String,
    /// The wheel's file name.
    pub filename: String,
    /// The SHA-256 of the wheel, where pip said it.
    pub sha256: Option<String>,
    /// What the package says it requires.
    pub requires: Vec<String>,
}

/// pip's installation report, as far as it is read.
#[derive(Debug, Deserialize)]
struct Report {
    install: Vec<Item>,
}

#[derive(Debug, Deserialize)]
struct Item {
    download_info: Download,
    metadata: Metadata,
}

#[derive(Debug, Deserialize)]
struct Download {
    url: String,
    #[serde(default)]
    archive_info: Option<Archive>,
}

#[derive(Debug, Deserialize)]
struct Archive {
    #[serde(default)]
    hashes: Option<Hashes>,
}

#[derive(Debug, Deserialize)]
struct Hashes {
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Metadata {
    name: String,
    version: String,
    #[serde(default)]
    requires_dist: Vec<String>,
}

/// What a report says would be installed. A report names each wheel by
/// where it is fetched from: the file's name is the end of that.
pub fn planned(report: &str) -> Result<Vec<Planned>, String> {
    let report: Report = serde_json::from_str(report).map_err(|error| format!("pip's report could not be read: {error}"))?;
    report
        .install
        .into_iter()
        .map(|item| {
            let filename = unescaped(item.download_info.url.split(['?', '#']).next().unwrap_or_default().rsplit('/').next().unwrap_or_default());
            // Rule 1.
            if !filename.ends_with(".whl") {
                return Err(format!("pip resolved {} to {filename:?}, which is no wheel", item.metadata.name));
            }
            Ok(Planned {
                name: normalized(&item.metadata.name),
                shown: item.metadata.name,
                version: item.metadata.version,
                filename,
                sha256: item.download_info.archive_info.and_then(|archive| archive.hashes).and_then(|hashes| hashes.sha256),
                requires: item.metadata.requires_dist,
            })
        })
        .collect()
}

/// `escaped`, with each `%` and its two hexadecimal digits the byte
/// they say: a wheel's name in a URL, as its file is named. A version
/// such as `2.5.0+cpu` is written `2.5.0%2Bcpu` there.
fn unescaped(escaped: &str) -> String {
    let (bytes, mut plain, mut at) = (escaped.as_bytes(), Vec::with_capacity(escaped.len()), 0);
    while at < bytes.len() {
        let byte = match (bytes[at], bytes.get(at + 1..at + 3).and_then(|digits| std::str::from_utf8(digits).ok()).and_then(|digits| u8::from_str_radix(digits, 16).ok())) {
            (b'%', Some(byte)) => {
                at += 2;
                byte
            }
            (byte, _) => byte,
        };
        plain.push(byte);
        at += 1;
    }
    String::from_utf8_lossy(&plain).into_owned()
}

/// The end of `written`, where pip says why it failed: rule 5.
fn said(written: &[u8]) -> String {
    let text = String::from_utf8_lossy(written);
    let text = text.trim();
    match text.char_indices().rev().nth(SAID) {
        Some((at, _)) => format!("…{}", &text[at..]),
        None => text.to_string(),
    }
}

/// Run `program` with `arguments`, to its end: rule 4. What it wrote
/// to its output, or what it said of its failure.
async fn run(program: &Path, arguments: Vec<OsString>, what: &str) -> Result<Vec<u8>, String> {
    let output = tokio::process::Command::new(program)
        .args(arguments)
        .env("PIP_NO_INPUT", "1")
        .env("PIP_DISABLE_PIP_VERSION_CHECK", "1")
        .env("PIP_NO_CACHE_DIR", "1")
        .env("PIP_ROOT_USER_ACTION", "ignore")
        .env("PIP_NO_COLOR", "1")
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("{what} could not be run: {} did not start: {error}", program.display()))?;
    if !output.status.success() {
        let why = if output.stderr.iter().any(|byte| !byte.is_ascii_whitespace()) { said(&output.stderr) } else { said(&output.stdout) };
        return Err(format!("{what} failed: {why}"));
    }
    Ok(output.stdout)
}

/// pip, told to work on the environment, with `arguments`.
async fn pip(paths: &Paths, arguments: Vec<OsString>, what: &str) -> Result<Vec<u8>, String> {
    let mut whole: Vec<OsString> = vec!["-m".into(), "pip".into(), "--python".into(), paths.interpreter().into()];
    whole.extend(arguments);
    run(&paths.python, whole, what).await
}

/// Make the environment anew, with nothing installed in it. What was
/// there is gone.
pub async fn make(paths: &Paths) -> Result<(), String> {
    let environment = paths.environment();
    match tokio::fs::remove_dir_all(&environment).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("the environment at {} could not be cleared: {error}", environment.display())),
    }
    run(&paths.python, vec!["-m".into(), "venv".into(), "--without-pip".into(), environment.into()], "making the environment").await?;
    Ok(())
}

/// What pip resolved, read from the report it wrote in `folder`.
async fn reported(folder: &Path) -> Result<Vec<Planned>, String> {
    let report = folder.join("report.json");
    let text = tokio::fs::read_to_string(&report).await.map_err(|error| format!("pip wrote no report: {error}"))?;
    planned(&text)
}

/// What would be installed for `requirements`, given what is installed
/// now: rules 1 and 3. Only what would change is answered. `pinned`
/// are requirements nothing may move from, and `upgrade` asks for the
/// newest that every requirement allows.
pub async fn resolve(paths: &Paths, requirements: &[String], pinned: &[String], upgrade: bool) -> Result<Vec<Planned>, String> {
    let folder = paths.scratch("resolve").await?;
    let resolved = async {
        let mut arguments: Vec<OsString> = vec!["install".into(), "--dry-run".into(), "--only-binary".into(), ":all:".into(), "--quiet".into(), "--report".into(), folder.join("report.json").into()];
        if upgrade {
            arguments.push("--upgrade".into());
        }
        if !pinned.is_empty() {
            let constraints = folder.join("constraints.txt");
            tokio::fs::write(&constraints, pinned.join("\n")).await.map_err(|error| format!("the constraints could not be written: {error}"))?;
            arguments.extend(["--constraint".into(), constraints.into()]);
        }
        arguments.extend(requirements.iter().map(OsString::from));
        pip(paths, arguments, "resolving the requirements").await?;
        reported(&folder).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&folder).await;
    resolved
}

/// Everything `requirements` need, resolved from the wheels in
/// `wheels` alone, with nothing asked of the index and nothing taken
/// from what is installed: the whole set, by normalized name.
pub async fn closure(paths: &Paths, requirements: &[String], wheels: &Path) -> Result<Vec<String>, String> {
    if requirements.is_empty() {
        return Ok(Vec::new());
    }
    let folder = paths.scratch("closure").await?;
    let resolved = async {
        let mut arguments: Vec<OsString> = vec!["install".into(), "--dry-run".into(), "--ignore-installed".into(), "--no-index".into(), "--find-links".into(), wheels.into(), "--quiet".into(), "--report".into(), folder.join("report.json").into()];
        arguments.extend(requirements.iter().map(OsString::from));
        pip(paths, arguments, "working out what is still needed").await?;
        reported(&folder).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&folder).await;
    resolved.map(|planned| planned.into_iter().map(|planned| planned.name).collect())
}

/// Fetch the wheels of `planned` from the index into `folder`: rule 1.
/// Each is fetched alone, with nothing it requires.
pub async fn download(paths: &Paths, planned: &[Planned], folder: &Path) -> Result<(), String> {
    if planned.is_empty() {
        return Ok(());
    }
    let mut arguments: Vec<OsString> = vec!["download".into(), "--no-deps".into(), "--only-binary".into(), ":all:".into(), "--quiet".into(), "--dest".into(), folder.into()];
    arguments.extend(planned.iter().map(|planned| OsString::from(format!("{}=={}", planned.shown, planned.version))));
    pip(paths, arguments, "fetching the wheels").await?;
    Ok(())
}

/// Install the wheels at `wheels` into the environment, as they are:
/// rule 2.
pub async fn install(paths: &Paths, wheels: &[PathBuf]) -> Result<(), String> {
    if wheels.is_empty() {
        return Ok(());
    }
    let mut arguments: Vec<OsString> = vec!["install".into(), "--no-index".into(), "--no-deps".into(), "--no-compile".into(), "--quiet".into()];
    arguments.extend(wheels.iter().map(OsString::from));
    pip(paths, arguments, "installing the wheels").await?;
    Ok(())
}

/// Remove the packages `names` from the environment.
pub async fn uninstall(paths: &Paths, names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let mut arguments: Vec<OsString> = vec!["uninstall".into(), "--yes".into(), "--quiet".into()];
    arguments.extend(names.iter().map(OsString::from));
    pip(paths, arguments, "removing the packages").await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_says_each_wheel_that_would_be_installed() {
        let report = r#"{"version":"1","pip_version":"24.3.1","install":[
            {"download_info":{"url":"https://files.pythonhosted.org/packages/1a/b2/idna-3.21-py3-none-any.whl","archive_info":{"hash":"sha256=387a","hashes":{"sha256":"387a"}}},"is_direct":false,"is_yanked":false,"requested":true,
             "metadata":{"metadata_version":"2.4","name":"idna","version":"3.21"}},
            {"download_info":{"url":"https://files.pythonhosted.org/packages/70/7d/Typing_Extensions-4.12.2-py3-none-any.whl#sha256=97de","archive_info":{"hashes":{"sha256":"97de"}}},"requested":false,
             "metadata":{"name":"Typing_Extensions","version":"4.12.2","requires_dist":["idna<4,>=2.5","PySocks!=1.5.7; extra == \"socks\""]}},
            {"download_info":{"url":"file:///sorcerer/tmp/x/certifi-2025.11.12-py3-none-any.whl","archive_info":{}},"metadata":{"name":"certifi","version":"2025.11.12"}}
        ],"environment":{}}"#;
        let planned = planned(report).expect("a report");
        assert_eq!(planned.len(), 3);
        assert_eq!(planned[0], Planned { name: "idna".to_string(), shown: "idna".to_string(), version: "3.21".to_string(), filename: "idna-3.21-py3-none-any.whl".to_string(), sha256: Some("387a".to_string()), requires: Vec::new() });
        // A name is kept as written and by its normalized form, and the file's name is the end of where it is fetched from.
        assert_eq!((planned[1].name.as_str(), planned[1].shown.as_str(), planned[1].filename.as_str(), planned[1].requires.len()), ("typing-extensions", "Typing_Extensions", "Typing_Extensions-4.12.2-py3-none-any.whl", 2));
        // A wheel resolved from a file has no hash said of it.
        assert_eq!((planned[2].name.as_str(), planned[2].sha256.clone()), ("certifi", None));
        // Nothing to install is a report too.
        assert_eq!(super::planned(r#"{"install":[]}"#), Ok(Vec::new()));
        // What is no wheel, and what is no report, are refused.
        assert!(super::planned(r#"{"install":[{"download_info":{"url":"https://files.pythonhosted.org/x/x-1.0.tar.gz"},"metadata":{"name":"x","version":"1.0"}}]}"#).is_err_and(|why| why.contains("no wheel")));
        assert!(super::planned("ERROR: no").is_err());
        // A file's name is written plainly, however its URL escapes it.
        assert_eq!(unescaped("torch-2.5.0%2Bcpu-cp313-cp313-linux_x86_64.whl"), "torch-2.5.0+cpu-cp313-cp313-linux_x86_64.whl");
        assert_eq!(unescaped("100%.whl"), "100%.whl");
    }

    #[test]
    fn a_failure_is_said_by_its_end() {
        assert_eq!(said(b"  ERROR: No matching distribution found for x\n"), "ERROR: No matching distribution found for x");
        let long = "a".repeat(SAID * 2) + "the end";
        let end = said(long.as_bytes());
        assert!(end.starts_with('…') && end.ends_with("the end") && end.chars().count() <= SAID + 2);
    }

    #[test]
    fn the_environment_is_beside_what_is_fetched_for_a_moment() {
        let paths = Paths { python: PathBuf::from("python3"), home: PathBuf::from("/sorcerer") };
        assert_eq!(paths.environment(), PathBuf::from("/sorcerer").join("env"));
        assert!(paths.interpreter().starts_with(paths.environment()));
    }
}
