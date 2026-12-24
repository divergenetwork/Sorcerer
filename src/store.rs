//! What is kept, in the tool's two databases: the packages, and the
//! agent's files, which [`files`](crate::files) keeps in the tables
//! made here.
//!
//! The proxy beside the program serves it Postgres on the loopback, in
//! three scopes. Two are used here:
//!
//! - **`Image`**, shared by every Sorcerer of the same image: the
//!   wheels, each once. A wheel is the file a package is installed
//!   from.
//! - **`Instance`**, this Sorcerer's alone: what its agent asked for,
//!   and the exact set of packages that resolved to.
//!
//! The rules:
//!
//! 1. **A wheel is kept once, by the SHA-256 of its bytes**, however
//!    many Sorcerers install it. One that is there is not stored
//!    again, and not fetched from the index again.
//! 2. **A wheel is whole or it is not there.** Its pieces and its row
//!    are one transaction, so no reader finds a part of one. It is
//!    checked against its SHA-256 as it is read back.
//! 3. **A wheel is never deleted.** Another Sorcerer may be installed
//!    from it, and one Sorcerer cannot see what another uses. It goes
//!    when the image's database goes.
//! 4. **What an instance has is its own.** No Sorcerer reads or
//!    changes another's: each has a database of its own, which goes
//!    with the agent or the tool it is of.
//! 5. **What an instance has changes whole.** What was asked for and
//!    what is installed are replaced in one transaction: both as they
//!    were, or both as they are now.

use std::path::Path;

use diverge_sdk::container_proxy::inside::{Client, Scope};
use sha2::{Digest as _, Sha256};
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::OnceCell;

/// How many bytes one piece of a wheel holds at most.
pub const PIECE: usize = 4 * 1024 * 1024;

/// How many times making the tables is tried: two Sorcerers that start
/// at the same moment may make one table at once, and one of them is
/// refused.
const ENSURED: u32 = 3;

/// The wheels: rules 1 to 3. `pieces` is how many pieces it is kept
/// in.
pub const WHEELS: &str = "create table if not exists wheels (sha256 text primary key, filename text not null, bytes bigint not null, pieces integer not null, stored timestamptz not null default now())";

/// A wheel's pieces, in order.
pub const PIECES: &str = "create table if not exists wheel_pieces (sha256 text not null, part integer not null, data bytea not null, primary key (sha256, part))";

/// A wheel is compressed already: Postgres is told not to try again.
pub const UNCOMPRESSED: &str = "alter table wheel_pieces alter column data set storage external";

/// What the instance's agent asked for, each by its normalized name:
/// rules 4 and 5.
pub const REQUESTED: &str = "create table if not exists requested (name text primary key, requirement text not null)";

/// What is installed in the instance: rules 4 and 5. `requires` is
/// what the package says it requires, as its metadata writes it.
pub const INSTALLED: &str = "create table if not exists installed (name text primary key, shown text not null, version text not null, sha256 text not null, filename text not null, requires text[] not null)";

/// The agent's files, each by its path within the folder: a
/// `directory`, a `file` of the bytes `sha256` names, or a `link` to
/// `target`. See [`files`](crate::files).
pub const FILES: &str = "create table if not exists files (path text primary key, kind text not null, sha256 text, target text, mode bigint not null)";

/// The bytes of the agent's files, each once, by their SHA-256.
pub const FILE_CONTENTS: &str = "create table if not exists file_contents (sha256 text primary key, bytes bigint not null, pieces integer not null)";

/// Those bytes' pieces, in order, which go with them.
pub const FILE_PIECES: &str = "create table if not exists file_pieces (sha256 text not null references file_contents (sha256) on delete cascade, part integer not null, data bytea not null, primary key (sha256, part))";

/// One package that is installed, as it is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Its normalized name: what it is kept and listed by.
    pub name: String,
    /// Its name as its metadata writes it.
    pub shown: String,
    /// Its version.
    pub version: String,
    /// The SHA-256 of the wheel it was installed from.
    pub sha256: String,
    /// That wheel's file name.
    pub filename: String,
    /// What it says it requires.
    pub requires: Vec<String>,
}

/// One thing an agent asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requested {
    /// The package's normalized name.
    pub name: String,
    /// The requirement, as it was asked for.
    pub requirement: String,
}

/// What a database's failure says.
pub fn failed(error: sqlx::Error) -> String {
    format!("the database could not be used: {error}")
}

/// The two pools, each made and its tables ensured on first use. A
/// failure leaves nothing behind, so the next use tries again.
#[derive(Default)]
pub struct Store {
    image: OnceCell<PgPool>,
    instance: OnceCell<PgPool>,
}

/// A pool on `url`, with `statements` run.
async fn pool<'a>(cell: &'a OnceCell<PgPool>, url: String, statements: &[&'static str]) -> Result<&'a PgPool, String> {
    cell.get_or_try_init(|| async {
        let pool = PgPoolOptions::new().max_connections(4).connect(&url).await?;
        let mut attempt = 1;
        loop {
            let ensured = async {
                for statement in statements {
                    sqlx::query(*statement).execute(&pool).await?;
                }
                Ok::<_, sqlx::Error>(())
            };
            match ensured.await {
                Ok(()) => break,
                Err(error) if attempt == ENSURED => return Err(error),
                Err(_) => attempt += 1,
            }
        }
        Ok(pool)
    })
    .await
    .map_err(failed)
}

impl Store {
    /// The image's database: the wheels.
    pub async fn image(&self, client: &Client) -> Result<&PgPool, String> {
        pool(&self.image, client.postgres_url(Scope::Image), &[WHEELS, PIECES, UNCOMPRESSED]).await
    }

    /// This instance's database: what it has, and its agent's files.
    pub async fn instance(&self, client: &Client) -> Result<&PgPool, String> {
        pool(&self.instance, client.postgres_url(Scope::Instance), &[REQUESTED, INSTALLED, FILES, FILE_CONTENTS, FILE_PIECES]).await
    }
}

/// Which of the wheels `sha256` names the image's database has: rule
/// 1.
pub async fn held(image: &PgPool, sha256: &[String]) -> Result<Vec<String>, String> {
    let rows = sqlx::query("select sha256 from wheels where sha256 = any($1)").bind(sha256).fetch_all(image).await.map_err(failed)?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// The SHA-256 of the file at `path`, in hexadecimal, and how many
/// bytes it is.
pub async fn digest(path: &Path) -> Result<(String, u64), String> {
    let mut file = tokio::fs::File::open(path).await.map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    let (mut hasher, mut piece, mut bytes) = (Sha256::new(), vec![0; 64 * 1024], 0u64);
    loop {
        let read = file.read(&mut piece).await.map_err(|error| format!("{} could not be read: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&piece[..read]);
        bytes += read as u64;
    }
    Ok((hex(&hasher.finalize()), bytes))
}

/// `bytes`, in hexadecimal.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Keep the wheel at `path`, whose SHA-256 is `sha256`, in the image's
/// database: rules 1 and 2. One that is there already is left as it
/// is.
pub async fn keep(image: &PgPool, sha256: &str, filename: &str, path: &Path) -> Result<(), String> {
    let unread = |error: std::io::Error| format!("{} could not be read: {error}", path.display());
    let mut file = tokio::fs::File::open(path).await.map_err(unread)?;
    let mut transaction = image.begin().await.map_err(failed)?;
    let (mut part, mut bytes) = (0i32, 0i64);
    loop {
        // One piece, filled as far as the file goes.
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
        // Another Sorcerer keeping the same wheel at the same moment
        // is waited for, and then nothing is done: rule 1.
        sqlx::query("insert into wheel_pieces (sha256, part, data) values ($1, $2, $3) on conflict do nothing").bind(sha256).bind(part).bind(&piece).execute(&mut *transaction).await.map_err(failed)?;
        part = part.checked_add(1).ok_or("the wheel is in more pieces than can be numbered")?;
        bytes += filled as i64;
    }
    // Rule 2: the row is what says the wheel is there, and is last.
    sqlx::query("insert into wheels (sha256, filename, bytes, pieces) values ($1, $2, $3, $4) on conflict do nothing").bind(sha256).bind(filename).bind(bytes).bind(part).execute(&mut *transaction).await.map_err(failed)?;
    transaction.commit().await.map_err(failed)
}

/// Write the wheel `sha256` to `path`, from the image's database, and
/// check it as it is written: rule 2.
pub async fn fetch(image: &PgPool, sha256: &str, path: &Path) -> Result<(), String> {
    let pieces: i32 = match sqlx::query("select pieces from wheels where sha256 = $1").bind(sha256).fetch_optional(image).await.map_err(failed)? {
        Some(row) => row.get(0),
        None => return Err(format!("the wheel {sha256} is not kept: the image's database no longer has it")),
    };
    let unwritten = |error: std::io::Error| format!("{} could not be written: {error}", path.display());
    let mut file = tokio::fs::File::create(path).await.map_err(unwritten)?;
    let mut hasher = Sha256::new();
    for part in 0..pieces {
        let row = sqlx::query("select data from wheel_pieces where sha256 = $1 and part = $2").bind(sha256).bind(part).fetch_optional(image).await.map_err(failed)?;
        let data: Vec<u8> = row.ok_or_else(|| format!("the wheel {sha256} is missing a piece"))?.get(0);
        hasher.update(&data);
        file.write_all(&data).await.map_err(unwritten)?;
    }
    file.flush().await.map_err(unwritten)?;
    if hex(&hasher.finalize()) != sha256 {
        let _ = tokio::fs::remove_file(path).await;
        return Err(format!("the wheel {sha256} is not what was kept: its bytes do not hash to it"));
    }
    Ok(())
}

/// What the instance's agent asked for, by name.
pub async fn requested(instance: &PgPool) -> Result<Vec<Requested>, String> {
    let rows = sqlx::query("select name, requirement from requested order by name").fetch_all(instance).await.map_err(failed)?;
    Ok(rows.iter().map(|row| Requested { name: row.get(0), requirement: row.get(1) }).collect())
}

/// What is installed in the instance, by name.
pub async fn installed(instance: &PgPool) -> Result<Vec<Installed>, String> {
    let rows = sqlx::query("select name, shown, version, sha256, filename, requires from installed order by name").fetch_all(instance).await.map_err(failed)?;
    Ok(rows.iter().map(|row| Installed { name: row.get(0), shown: row.get(1), version: row.get(2), sha256: row.get(3), filename: row.get(4), requires: row.get(5) }).collect())
}

/// What the instance has is now `requested` and `installed`: rule 5.
pub async fn replace(instance: &PgPool, requested: &[Requested], installed: &[Installed]) -> Result<(), String> {
    let mut transaction = instance.begin().await.map_err(failed)?;
    sqlx::query("delete from requested").execute(&mut *transaction).await.map_err(failed)?;
    sqlx::query("delete from installed").execute(&mut *transaction).await.map_err(failed)?;
    for one in requested {
        sqlx::query("insert into requested (name, requirement) values ($1, $2)").bind(&one.name).bind(&one.requirement).execute(&mut *transaction).await.map_err(failed)?;
    }
    for one in installed {
        sqlx::query("insert into installed (name, shown, version, sha256, filename, requires) values ($1, $2, $3, $4, $5, $6)")
            .bind(&one.name)
            .bind(&one.shown)
            .bind(&one.version)
            .bind(&one.sha256)
            .bind(&one.filename)
            .bind(&one.requires)
            .execute(&mut *transaction)
            .await
            .map_err(failed)?;
    }
    transaction.commit().await.map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wheel_is_kept_by_its_hash_and_an_instances_packages_by_their_names() {
        assert!(WHEELS.contains("sha256 text primary key"));
        assert!(PIECES.contains("primary key (sha256, part)"));
        assert!(REQUESTED.contains("name text primary key") && INSTALLED.contains("name text primary key"));
        assert_eq!(hex(&[0, 0x0f, 0xff]), "000fff");
    }

    fn package(name: &str, version: &str, sha256: &str) -> Installed {
        Installed { name: name.to_string(), shown: name.to_string(), version: version.to_string(), sha256: sha256.to_string(), filename: format!("{name}-{version}-py3-none-any.whl"), requires: vec!["idna<4,>=2.5".to_string()] }
    }

    /// Everything this asks of the databases, against real ones: run
    /// with `SORCERER_TEST_POSTGRES` set to the URL of a server whose
    /// `postgres` database may be used to make others. Without it,
    /// nothing is tested here.
    #[test]
    fn wheels_are_shared_and_what_an_instance_has_is_its_own() {
        let Ok(url) = std::env::var("SORCERER_TEST_POSTGRES") else { return };
        tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime").block_on(async {
            // One database stands for the image's, and two for two instances'.
            let admin = PgPool::connect(&format!("{url}/postgres")).await.expect("the server");
            let tag = std::process::id();
            let names = [format!("sorcerer_image_{tag}"), format!("sorcerer_one_{tag}"), format!("sorcerer_two_{tag}")];
            for name in &names {
                sqlx::query(sqlx::AssertSqlSafe(format!("create database {name}"))).execute(&admin).await.expect("a database");
            }
            let (image, one, two) = (OnceCell::new(), OnceCell::new(), OnceCell::new());
            let image = pool(&image, format!("{url}/{}", names[0]), &[WHEELS, PIECES, UNCOMPRESSED]).await.expect("the image's");
            let one = pool(&one, format!("{url}/{}", names[1]), &[REQUESTED, INSTALLED]).await.expect("an instance's");
            let two = pool(&two, format!("{url}/{}", names[2]), &[REQUESTED, INSTALLED]).await.expect("an instance's");

            // A wheel in several pieces is kept whole, once, and read back as it was.
            let folder = std::env::temp_dir().join(format!("sorcerer-store-{tag}"));
            tokio::fs::create_dir_all(&folder).await.expect("a folder");
            let (large, small) = (folder.join("large.whl"), folder.join("small.whl"));
            let bytes: Vec<u8> = (0..PIECE * 2 + 1234).map(|at| (at % 251) as u8).collect();
            tokio::fs::write(&large, &bytes).await.expect("written");
            tokio::fs::write(&small, b"wheel").await.expect("written");
            let ((large_hash, large_bytes), (small_hash, _)) = (digest(&large).await.expect("hashed"), digest(&small).await.expect("hashed"));
            assert_eq!(large_bytes as usize, bytes.len());
            assert_eq!(held(image, &[large_hash.clone(), small_hash.clone()]).await, Ok(Vec::new()));
            keep(image, &large_hash, "large.whl", &large).await.expect("kept");
            // Kept again, by another Sorcerer, it is the same one wheel.
            keep(image, &large_hash, "large.whl", &large).await.expect("kept");
            keep(image, &small_hash, "small.whl", &small).await.expect("kept");
            let counted: (i64, i64) = (sqlx::query("select count(*) from wheels").fetch_one(image).await.expect("counted").get(0), sqlx::query("select count(*) from wheel_pieces where sha256 = $1").bind(&large_hash).fetch_one(image).await.expect("counted").get(0));
            assert_eq!(counted, (2, 3));
            let mut have = held(image, &[large_hash.clone(), small_hash.clone(), "0".repeat(64)]).await.expect("held");
            have.sort();
            let mut both = vec![large_hash.clone(), small_hash.clone()];
            both.sort();
            assert_eq!(have, both);
            let back = folder.join("back.whl");
            fetch(image, &large_hash, &back).await.expect("fetched");
            assert_eq!(tokio::fs::read(&back).await.expect("read"), bytes);
            // One that is not kept, and one whose bytes are not what was kept, are refused.
            assert!(fetch(image, &"0".repeat(64), &back).await.is_err());
            sqlx::query("update wheel_pieces set data = $2 where sha256 = $1 and part = 0").bind(&small_hash).bind(&b"other"[..]).execute(image).await.expect("spoiled");
            assert!(fetch(image, &small_hash, &back).await.is_err_and(|why| why.contains("do not hash")));

            // What an instance has is its own, and changes whole.
            let asked = vec![Requested { name: "requests".to_string(), requirement: "requests>=2".to_string() }];
            let set = vec![package("requests", "2.34.2", &large_hash), package("idna", "3.21", &small_hash)];
            replace(one, &asked, &set).await.expect("replaced");
            assert_eq!(requested(one).await, Ok(asked.clone()));
            // Listed by name.
            assert_eq!(installed(one).await.expect("read").iter().map(|package| package.name.clone()).collect::<Vec<_>>(), ["idna", "requests"]);
            assert_eq!(installed(one).await.expect("read")[1], set[0]);
            assert_eq!((requested(two).await, installed(two).await), (Ok(Vec::new()), Ok(Vec::new())));
            // The same wheel, in another instance, is another instance's own row.
            replace(two, &[], &[package("idna", "3.21", &small_hash)]).await.expect("replaced");
            replace(one, &[], &[]).await.expect("replaced");
            assert_eq!((installed(one).await.expect("read").len(), installed(two).await.expect("read").len()), (0, 1));
            // A change that fails part way leaves what was there: the same name twice is refused.
            let twice = vec![package("idna", "3.21", &small_hash), package("idna", "3.20", &small_hash)];
            assert!(replace(two, &asked, &twice).await.is_err());
            assert_eq!((requested(two).await, installed(two).await.expect("read").len()), (Ok(Vec::new()), 1));

            for pool in [image, one, two] {
                pool.close().await;
            }
            for name in &names {
                let _ = sqlx::query(sqlx::AssertSqlSafe(format!("drop database {name} with (force)"))).execute(&admin).await;
            }
            let _ = tokio::fs::remove_dir_all(&folder).await;
        });
    }
}
