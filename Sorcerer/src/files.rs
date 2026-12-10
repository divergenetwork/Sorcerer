//! The agent's files: the one folder a script writes in, kept from one
//! container to the next.
//!
//! A container's disk is new at every start, so the folder is kept in
//! the instance's database, and written out again at each start.
//!
//! The rules:
//!
//! 1. **What is kept is what is in the folder**: its files, its
//!    folders and its symbolic links, each by its path, with its mode.
//!    Anything else, a socket or a pipe, is not kept, and neither is a
//!    name that is not UTF-8.
//! 2. **A file's bytes are kept once**, by their SHA-256, however many
//!    paths have them.
//! 3. **A save changes what is kept whole**: one transaction, in which
//!    what was added or changed is written and what is gone is
//!    removed. It is all as it was, or all as the folder is now.
//! 4. **Only what changed is read.** A file whose size and times are
//!    what they were when it was last saved or restored is not read
//!    again.
//! 5. **A link is never followed.** A link is kept as a link, whatever
//!    it points at, and a file is opened as a file or not at all. What
//!    saves is root, and a script chooses what its links point at.
//! 6. **The folder is saved only when nothing is writing in it**: the
//!    caller sees to it that every process of a run is gone first.
//! 7. **There is a most that is kept**: [`MOST`] paths, of
//!    [`LARGEST`] bytes in all. A folder over either is not saved at
//!    all, and what was kept before stays.
//! 8. **A restore makes the folder exactly what is kept**: what was in
//!    it is gone. Every byte is checked against its SHA-256.

// Nothing runs a script yet, and so nothing saves: the tool that runs
// one is what comes next. What is kept is restored at every start all
// the same.
#![allow(dead_code, reason = "saved by the tool that runs a script, which is not written yet")]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use sqlx::{PgPool, Row as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::store::{PIECE, failed, hex};

/// How many paths are kept at most: rule 7.
pub const MOST: usize = 10_000;

/// How many bytes of files are kept at most, in all: rule 7.
pub const LARGEST: u64 = 512 * 1024 * 1024;

/// How deep a folder may be within the folder.
const DEEPEST: usize = 64;

/// What a path is: rule 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A folder.
    Directory,
    /// A file, of these bytes.
    File {
        /// The SHA-256 of its bytes.
        sha256: String,
    },
    /// A symbolic link, to this.
    Link {
        /// What it points at, as it is written.
        target: String,
    },
}

/// One path that is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// What it is.
    pub kind: Kind,
    /// Its permission bits; nothing where there are none.
    pub mode: u32,
}

/// A file's size and times, as they were when its bytes were last
/// read: rule 4.
type Stamp = (u64, u128, i128);

/// What is kept, as this container last saw it: what the database
/// has, and the stamp of each file as it is in the folder.
#[derive(Debug, Default)]
pub struct Known {
    entries: BTreeMap<String, Entry>,
    stamps: BTreeMap<String, Stamp>,
}

/// What a save changed, each by its path, in order.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    /// What was not kept before.
    pub added: Vec<String>,
    /// What was kept, and is now something else.
    pub changed: Vec<String>,
    /// What was kept, and is gone.
    pub removed: Vec<String>,
}

/// A file's stamp.
fn stamp(metadata: &std::fs::Metadata) -> Stamp {
    let modified = metadata.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map(|since| since.as_nanos()).unwrap_or_default();
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt as _;
        i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec())
    };
    #[cfg(not(unix))]
    let changed = 0;
    (metadata.len(), modified, changed)
}

/// A path's permission bits.
fn mode(metadata: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

/// Open the file at `path` to be read, as a file and nothing else:
/// rule 5. A link is not followed, and what is no file is refused.
fn opened(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("it is no file"));
    }
    Ok(file)
}

/// The SHA-256 of the file at `path`.
fn hashed(path: &Path) -> std::io::Result<String> {
    let (mut file, mut hasher, mut piece) = (opened(path)?, Sha256::new(), vec![0; 64 * 1024]);
    loop {
        let read = file.read(&mut piece)?;
        if read == 0 {
            return Ok(hex(&hasher.finalize()));
        }
        hasher.update(&piece[..read]);
    }
}

/// One path found in the folder.
struct Found {
    entry: Entry,
    stamp: Option<Stamp>,
    at: PathBuf,
}

/// What is in the folder at `root` now: rules 1, 4, 5 and 7. `prior`
/// is each file's stamp and SHA-256 as it was last read.
fn scan(root: &Path, prior: &BTreeMap<String, (Stamp, String)>) -> Result<BTreeMap<String, Found>, String> {
    let unread = |path: &Path, error: std::io::Error| format!("{} could not be read: {error}", path.display());
    let (mut found, mut bytes) = (BTreeMap::new(), 0u64);
    let mut folders = vec![(root.to_path_buf(), String::new(), 0usize)];
    while let Some((folder, within, depth)) = folders.pop() {
        for item in std::fs::read_dir(&folder).map_err(|error| unread(&folder, error))? {
            let item = item.map_err(|error| unread(&folder, error))?;
            // Rule 1: a name that is not UTF-8 is not kept.
            let Some(name) = item.file_name().to_str().map(str::to_string) else { continue };
            let (at, path) = (item.path(), if within.is_empty() { name.clone() } else { format!("{within}/{name}") });
            // Rule 5: the path itself, never what it points at.
            let metadata = std::fs::symlink_metadata(&at).map_err(|error| unread(&at, error))?;
            let kind = metadata.file_type();
            let one = if kind.is_symlink() {
                let Some(target) = std::fs::read_link(&at).map_err(|error| unread(&at, error))?.to_str().map(str::to_string) else { continue };
                Found { entry: Entry { kind: Kind::Link { target }, mode: 0 }, stamp: None, at }
            } else if kind.is_dir() {
                if depth + 1 > DEEPEST {
                    return Err(format!("{path} is more than {DEEPEST} folders deep"));
                }
                folders.push((at.clone(), path.clone(), depth + 1));
                Found { entry: Entry { kind: Kind::Directory, mode: mode(&metadata) }, stamp: None, at }
            } else if kind.is_file() {
                bytes += metadata.len();
                // Rule 7.
                if bytes > LARGEST {
                    return Err(format!("the files are more than {LARGEST} bytes in all"));
                }
                let now = stamp(&metadata);
                // Rule 4.
                let sha256 = match prior.get(&path) {
                    Some((then, sha256)) if *then == now => sha256.clone(),
                    _ => hashed(&at).map_err(|error| unread(&at, error))?,
                };
                Found { entry: Entry { kind: Kind::File { sha256 }, mode: mode(&metadata) }, stamp: Some(now), at }
            } else {
                // Rule 1.
                continue;
            };
            found.insert(path, one);
            // Rule 7.
            if found.len() > MOST {
                return Err(format!("the files are more than {MOST} paths"));
            }
        }
    }
    Ok(found)
}

/// Keep the bytes of the file at `path`, which hash to `sha256`:
/// rules 2 and 5. They are checked as they are read: a file that is no
/// longer those bytes is refused.
async fn keep(transaction: &mut sqlx::PgConnection, sha256: &str, path: &Path) -> Result<(), String> {
    let unread = |error: std::io::Error| format!("{} could not be read: {error}", path.display());
    let file = {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || opened(&path)).await.map_err(|error| error.to_string())?.map_err(unread)?
    };
    let mut file = tokio::fs::File::from_std(file);
    // The row first: the pieces are of it.
    sqlx::query("insert into file_contents (sha256, bytes, pieces) values ($1, 0, 0)").bind(sha256).execute(&mut *transaction).await.map_err(failed)?;
    let (mut hasher, mut part, mut bytes) = (Sha256::new(), 0i32, 0i64);
    loop {
        let (mut piece, mut filled) = (vec![0; PIECE], 0);
        while filled < PIECE {
            let read = file.read(&mut piece[filled..]).await.map_err(unread)?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        if filled == 0 {
            break;
        }
        piece.truncate(filled);
        hasher.update(&piece);
        sqlx::query("insert into file_pieces (sha256, part, data) values ($1, $2, $3)").bind(sha256).bind(part).bind(&piece).execute(&mut *transaction).await.map_err(failed)?;
        part = part.checked_add(1).ok_or("a file is in more pieces than can be numbered")?;
        bytes += filled as i64;
    }
    if hex(&hasher.finalize()) != sha256 {
        return Err(format!("{} changed as it was saved", path.display()));
    }
    sqlx::query("update file_contents set bytes = $2, pieces = $3 where sha256 = $1").bind(sha256).bind(bytes).bind(part).execute(&mut *transaction).await.map_err(failed)?;
    Ok(())
}

/// What a kind is called in the database, with what it has.
fn stated(kind: &Kind) -> (&'static str, Option<&str>, Option<&str>) {
    match kind {
        Kind::Directory => ("directory", None, None),
        Kind::File { sha256 } => ("file", Some(sha256), None),
        Kind::Link { target } => ("link", None, Some(target)),
    }
}

/// Save the folder at `root`: rules 1 to 7. `known` is what is kept,
/// and is what the folder is once this returns. The answer is what
/// changed.
pub async fn save(instance: &PgPool, root: &Path, known: &mut Known) -> Result<Changes, String> {
    let prior: BTreeMap<String, (Stamp, String)> = known
        .entries
        .iter()
        .filter_map(|(path, entry)| match (&entry.kind, known.stamps.get(path)) {
            (Kind::File { sha256 }, Some(stamp)) => Some((path.clone(), (*stamp, sha256.clone()))),
            _ => None,
        })
        .collect();
    let found = {
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || scan(&root, &prior)).await.map_err(|error| error.to_string())??
    };
    let mut changes = Changes::default();
    for (path, one) in &found {
        match known.entries.get(path) {
            None => changes.added.push(path.clone()),
            Some(was) if *was != one.entry => changes.changed.push(path.clone()),
            Some(_) => {}
        }
    }
    changes.removed = known.entries.keys().filter(|path| !found.contains_key(*path)).cloned().collect();
    if !(changes.added.is_empty() && changes.changed.is_empty() && changes.removed.is_empty()) {
        // Rule 3.
        let mut transaction = instance.begin().await.map_err(failed)?;
        let written: Vec<&String> = changes.added.iter().chain(&changes.changed).collect();
        // Rule 2: the bytes that are not kept yet, each once.
        let wanted: BTreeMap<&str, &Path> = written.iter().filter_map(|path| found.get(*path)).filter_map(|one| match &one.entry.kind {
            Kind::File { sha256 } => Some((sha256.as_str(), one.at.as_path())),
            _ => None,
        }).collect();
        let hashes: Vec<&str> = wanted.keys().copied().collect();
        let held: BTreeSet<String> = sqlx::query("select sha256 from file_contents where sha256 = any($1)").bind(&hashes).fetch_all(&mut *transaction).await.map_err(failed)?.iter().map(|row| row.get(0)).collect();
        for (sha256, at) in &wanted {
            if !held.contains(*sha256) {
                keep(&mut transaction, sha256, at).await?;
            }
        }
        for path in written {
            let Some(one) = found.get(path) else { continue };
            let (kind, sha256, target) = stated(&one.entry.kind);
            sqlx::query("insert into files (path, kind, sha256, target, mode) values ($1, $2, $3, $4, $5) on conflict (path) do update set kind = excluded.kind, sha256 = excluded.sha256, target = excluded.target, mode = excluded.mode")
                .bind(path)
                .bind(kind)
                .bind(sha256)
                .bind(target)
                .bind(i64::from(one.entry.mode))
                .execute(&mut *transaction)
                .await
                .map_err(failed)?;
        }
        sqlx::query("delete from files where path = any($1)").bind(&changes.removed).execute(&mut *transaction).await.map_err(failed)?;
        // Rule 2: bytes no path has are no longer kept; their pieces go with them.
        sqlx::query("delete from file_contents where not exists (select 1 from files where files.sha256 = file_contents.sha256)").execute(&mut *transaction).await.map_err(failed)?;
        transaction.commit().await.map_err(failed)?;
    }
    known.stamps = found.iter().filter_map(|(path, one)| one.stamp.map(|stamp| (path.clone(), stamp))).collect();
    known.entries = found.into_iter().map(|(path, one)| (path, one.entry)).collect();
    Ok(changes)
}

/// Whether `path` is one this tool wrote: components that each name
/// something, with `/` between them.
fn sound(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains('\0')) && (cfg!(unix) || !path.contains(['\\', ':']))
}

/// What the database keeps, by path.
async fn kept(instance: &PgPool) -> Result<BTreeMap<String, Entry>, String> {
    let rows = sqlx::query("select path, kind, sha256, target, mode from files order by path").fetch_all(instance).await.map_err(failed)?;
    let mut entries = BTreeMap::new();
    for row in &rows {
        let (path, kind, sha256, target, mode): (String, String, Option<String>, Option<String>, i64) = (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
        let kind = match (kind.as_str(), sha256, target) {
            ("directory", _, _) => Kind::Directory,
            ("file", Some(sha256), _) => Kind::File { sha256 },
            ("link", _, Some(target)) => Kind::Link { target },
            _ => return Err(format!("what is kept of {path} is not a file, a folder or a link")),
        };
        entries.insert(path, Entry { kind, mode: u32::try_from(mode).unwrap_or_default() });
    }
    Ok(entries)
}

/// Write the file at `at` from the bytes `sha256` names: rule 8.
async fn written(instance: &PgPool, sha256: &str, at: &Path) -> Result<(), String> {
    let unwritten = |error: std::io::Error| format!("{} could not be written: {error}", at.display());
    let pieces: i32 = sqlx::query("select pieces from file_contents where sha256 = $1").bind(sha256).fetch_optional(instance).await.map_err(failed)?.ok_or_else(|| format!("the bytes of {} are not kept", at.display()))?.get(0);
    let (mut file, mut hasher) = (tokio::fs::File::create(at).await.map_err(unwritten)?, Sha256::new());
    for part in 0..pieces {
        let data: Vec<u8> = sqlx::query("select data from file_pieces where sha256 = $1 and part = $2").bind(sha256).bind(part).fetch_optional(instance).await.map_err(failed)?.ok_or_else(|| format!("the bytes of {} are missing a piece", at.display()))?.get(0);
        hasher.update(&data);
        file.write_all(&data).await.map_err(unwritten)?;
    }
    file.flush().await.map_err(unwritten)?;
    if hex(&hasher.finalize()) != sha256 {
        return Err(format!("the bytes of {} are not what was kept", at.display()));
    }
    Ok(())
}

/// Give `at` to `owner`, itself and not what it points at.
fn given(at: &Path, owner: Option<(u32, u32)>) -> Result<(), String> {
    #[cfg(unix)]
    if let Some((user, group)) = owner {
        std::os::unix::fs::lchown(at, Some(user), Some(group)).map_err(|error| format!("{} could not be given to the account a script runs as: {error}", at.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (at, owner);
    Ok(())
}

/// Make the folder at `root` exactly what is kept: rule 8. Everything
/// in it is `owner`'s, the account a script runs as, where one is
/// given. The answer is what is kept.
pub async fn restore(instance: &PgPool, root: &Path, owner: Option<(u32, u32)>) -> Result<Known, String> {
    let unmade = |at: &Path, error: std::io::Error| format!("{} could not be made: {error}", at.display());
    match tokio::fs::remove_dir_all(root).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{} could not be cleared: {error}", root.display())),
    }
    tokio::fs::create_dir_all(root).await.map_err(|error| unmade(root, error))?;
    given(root, owner)?;
    let entries = kept(instance).await?;
    let mut stamps = BTreeMap::new();
    // By path, so a folder is made before what is in it.
    for (path, entry) in &entries {
        // What is kept is this tool's own writing, and is held to it all
        // the same: a path within the folder, in a folder that is kept.
        let within = path.rsplit_once('/').map(|(folder, _)| folder);
        if !sound(path) || within.is_some_and(|folder| entries.get(folder).is_none_or(|folder| folder.kind != Kind::Directory)) {
            return Err(format!("what is kept has a path that is not in the folder: {path:?}"));
        }
        let at = path.split('/').fold(root.to_path_buf(), |at, part| at.join(part));
        match &entry.kind {
            Kind::Directory => tokio::fs::create_dir(&at).await.map_err(|error| unmade(&at, error))?,
            Kind::File { sha256 } => written(instance, sha256, &at).await?,
            Kind::Link { target } => {
                #[cfg(unix)]
                tokio::fs::symlink(target, &at).await.map_err(|error| unmade(&at, error))?;
                #[cfg(not(unix))]
                let _ = target;
            }
        }
        #[cfg(unix)]
        if !matches!(entry.kind, Kind::Link { .. }) {
            use std::os::unix::fs::PermissionsExt as _;
            tokio::fs::set_permissions(&at, std::fs::Permissions::from_mode(entry.mode)).await.map_err(|error| unmade(&at, error))?;
        }
        given(&at, owner)?;
        if matches!(entry.kind, Kind::File { .. }) {
            stamps.insert(path.clone(), stamp(&tokio::fs::symlink_metadata(&at).await.map_err(|error| unmade(&at, error))?));
        }
    }
    Ok(Known { entries, stamps })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{FILES, FILE_CONTENTS, FILE_PIECES};

    #[test]
    fn a_path_that_is_kept_is_within_the_folder() {
        for path in ["a", "a/b.txt", "data/2026/x.csv", "a b/c d", ".hidden", "é"] {
            assert!(sound(path), "{path}");
        }
        for path in ["", "/a", "a/", "a//b", "..", "a/../b", "./a", "a/.", "a\0b"] {
            assert!(!sound(path), "{path:?}");
        }
    }

    /// The whole of it, against a real database: run with
    /// `SORCERER_TEST_POSTGRES` set to the URL of a server whose
    /// `postgres` database may be used to make others. Without it,
    /// nothing is tested here.
    #[test]
    fn a_folder_is_saved_as_it_changes_and_made_again_from_what_is_kept() {
        let Ok(url) = std::env::var("SORCERER_TEST_POSTGRES") else { return };
        tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime").block_on(async {
            let admin = PgPool::connect(&format!("{url}/postgres")).await.expect("the server");
            let name = format!("sorcerer_files_{}", std::process::id());
            sqlx::query(sqlx::AssertSqlSafe(format!("create database {name}"))).execute(&admin).await.expect("a database");
            let instance = PgPool::connect(&format!("{url}/{name}")).await.expect("a database");
            for statement in [FILES, FILE_CONTENTS, FILE_PIECES] {
                sqlx::query(statement).execute(&instance).await.expect("a table");
            }
            let home = std::env::temp_dir().join(format!("sorcerer-files-{}", std::process::id()));
            let (root, outside) = (home.join("files"), home.join("outside.txt"));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).expect("a folder");
            std::fs::write(&outside, "root's own").expect("written");
            let counted = |table: &'static str| {
                let instance = instance.clone();
                async move { sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!("select count(*) from {table}"))).fetch_one(&instance).await.expect("counted") }
            };

            // Nothing kept is an empty folder, made.
            let mut known = restore(&instance, &root, None).await.expect("restored");
            assert!(root.is_dir() && known.entries.is_empty());
            assert_eq!(save(&instance, &root, &mut known).await, Ok(Changes::default()));

            // Files, folders, an empty folder, a file in several pieces, and the same bytes twice.
            let large: Vec<u8> = (0..PIECE + 4321).map(|at| (at % 253) as u8).collect();
            std::fs::create_dir_all(root.join("data").join("deep")).expect("made");
            std::fs::create_dir(root.join("empty")).expect("made");
            std::fs::write(root.join("notes.txt"), "héllo\n").expect("written");
            std::fs::write(root.join("data").join("copy.txt"), "héllo\n").expect("written");
            std::fs::write(root.join("data").join("deep").join("large.bin"), &large).expect("written");
            let first = save(&instance, &root, &mut known).await.expect("saved");
            assert_eq!(first, Changes { added: ["data", "data/copy.txt", "data/deep", "data/deep/large.bin", "empty", "notes.txt"].map(String::from).to_vec(), ..Changes::default() });
            // Rule 2: two files of the same bytes are one content.
            assert_eq!((counted("files").await, counted("file_contents").await, counted("file_pieces").await), (6, 2, 3));
            // Saved again with nothing changed, nothing changes.
            assert_eq!(save(&instance, &root, &mut known).await, Ok(Changes::default()));

            // A file changed, one removed with its folder, one added.
            std::fs::write(root.join("notes.txt"), "changed\n").expect("written");
            std::fs::remove_dir_all(root.join("data").join("deep")).expect("removed");
            std::fs::write(root.join("empty").join("new.txt"), "new").expect("written");
            let second = save(&instance, &root, &mut known).await.expect("saved");
            assert_eq!(second, Changes { added: vec!["empty/new.txt".to_string()], changed: vec!["notes.txt".to_string()], removed: vec!["data/deep".to_string(), "data/deep/large.bin".to_string()] });
            // The bytes no path has are gone, with their pieces; the copy still has its own.
            assert_eq!((counted("files").await, counted("file_contents").await, counted("file_pieces").await), (5, 3, 3));

            // Rule 5: a link is kept as a link, and what it points at is not read.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::os::unix::fs::symlink(&outside, root.join("link")).expect("linked");
                std::os::unix::fs::symlink("notes.txt", root.join("near")).expect("linked");
                std::fs::set_permissions(root.join("notes.txt"), std::fs::Permissions::from_mode(0o640)).expect("set");
                let linked = save(&instance, &root, &mut known).await.expect("saved");
                assert_eq!(linked, Changes { added: vec!["link".to_string(), "near".to_string()], changed: vec!["notes.txt".to_string()], removed: Vec::new() });
                assert_eq!(known.entries["link"].kind, Kind::Link { target: outside.to_str().expect("a path").to_string() });
                assert_eq!(counted("file_contents").await, 3, "what a link points at is not kept");
                // A file that is swapped for a link is not read through it.
                assert!(opened(&root.join("link")).is_err());
            }

            // A new container: the folder is gone, and is made again as it was kept.
            std::fs::remove_dir_all(&root).expect("removed");
            let mut again = restore(&instance, &root, None).await.expect("restored");
            assert_eq!(std::fs::read_to_string(root.join("notes.txt")).expect("read"), "changed\n");
            assert_eq!(std::fs::read_to_string(root.join("data").join("copy.txt")).expect("read"), "héllo\n");
            assert_eq!(std::fs::read_to_string(root.join("empty").join("new.txt")).expect("read"), "new");
            assert!(!root.join("data").join("deep").exists());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                assert_eq!(std::fs::read_link(root.join("near")).expect("a link"), PathBuf::from("notes.txt"));
                assert_eq!(std::fs::read_link(root.join("link")).expect("a link"), outside);
                assert_eq!(std::fs::metadata(root.join("notes.txt")).expect("read").permissions().mode() & 0o777, 0o640);
            }
            // What was restored is what is kept: a save right after changes nothing, and reads nothing again.
            assert_eq!(save(&instance, &root, &mut again).await, Ok(Changes::default()));
            // What was in the folder and is not kept is gone at a restore.
            std::fs::write(root.join("stray.txt"), "stray").expect("written");
            restore(&instance, &root, None).await.expect("restored");
            assert!(!root.join("stray.txt").exists());

            // Rule 7: a folder over the most is not saved at all, and what was kept stays.
            let before = counted("files").await;
            let mut known = restore(&instance, &root, None).await.expect("restored");
            let many = root.join("many");
            std::fs::create_dir(&many).expect("made");
            for at in 0..=MOST {
                std::fs::write(many.join(format!("{at}")), "").expect("written");
            }
            assert!(save(&instance, &root, &mut known).await.is_err_and(|why| why.contains("more than")));
            assert_eq!(counted("files").await, before);
            // What is kept that names a path outside the folder is not written.
            sqlx::query("insert into files (path, kind, mode) values ('../escaped', 'directory', 0)").execute(&instance).await.expect("spoiled");
            assert!(restore(&instance, &root, None).await.is_err_and(|why| why.contains("not in the folder")));
            assert!(!home.join("escaped").exists());

            instance.close().await;
            let _ = sqlx::query(sqlx::AssertSqlSafe(format!("drop database {name} with (force)"))).execute(&admin).await;
            let _ = std::fs::remove_dir_all(&home);
        });
    }
}
