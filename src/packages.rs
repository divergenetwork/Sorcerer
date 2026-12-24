//! `pip_install`, `pip_uninstall` and `pip_list`: the packages of this
//! instance, and the environment they are unpacked into.
//!
//! The rules:
//!
//! 1. **The database is what an instance has.** What its agent asked
//!    for and what is installed are kept in the instance's database:
//!    see [`store`](crate::store). The environment on the container's
//!    disk is made from that, and is new with every container.
//! 2. **The environment is rebuilt whenever it may differ.** At every
//!    start, and after an operation that began to change it and did
//!    not finish: it is made anew, and every wheel the database names
//!    is unpacked into it. One routine does that: [`rebuild`]. A wheel
//!    is unpacked beside what is there only where it is a package the
//!    environment has not: an install that moves a version, and every
//!    uninstall, makes the environment anew, as what it is to be.
//! 3. **An operation answers after the database is changed, and does
//!    nothing after it answers.** One that fails, or is cut short,
//!    before that leaves the database as it was: it did not happen.
//! 4. **A wheel the image's database has is not fetched again.** It is
//!    read from the database, whichever instance put it there.
//! 5. **An install resolves everything that was ever asked for,
//!    together**, against what is installed. So a package installed
//!    before is not broken by one installed now, and is not moved
//!    unless it must be.
//! 6. **An uninstall is all or nothing.** Every name is checked before
//!    anything is removed. One that is not installed, or that
//!    something staying still requires, fails the whole of it.
//! 7. **An uninstall removes what is no longer needed**: a package
//!    that only the removed ones required goes with them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;

use crate::page::{self, Asked};
use crate::pip::{self, Paths, Planned};
use crate::requirement::{self, normalized};
use crate::store::{self, Installed, Requested};

/// `pip_install`'s parameters.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Install {
    /// The packages to install, each a requirement as pip writes one:
    /// a name, with optional extras and an optional version, as
    /// `requests`, `numpy>=2,<3` or `httpx[http2]`.
    pub packages: Vec<String>,
    /// Whether to move the named packages to the newest version that
    /// every requirement allows. Absent, a version that is installed
    /// and still allowed is kept.
    #[serde(default)]
    pub upgrade: bool,
}

/// `pip_uninstall`'s parameters.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Uninstall {
    /// The packages to uninstall, each by its name alone.
    pub packages: Vec<String>,
}

/// `pip_list`'s parameters.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct List {
    /// List only the packages after this one, by its name. The last
    /// `name` of one answer, to have the next page.
    #[serde(default)]
    pub after: Option<String>,
    /// List only the packages before this one, by its name. Alone, it
    /// asks for the page that ends just before it.
    #[serde(default)]
    pub before: Option<String>,
    /// How many to answer at most. Absent, 50.
    #[serde(default)]
    pub count: Option<u64>,
}

/// What an operation works with: the two databases, and where pip and
/// the environment are.
#[derive(Clone, Copy)]
pub struct Work<'a> {
    /// The image's database: the wheels.
    pub image: &'a PgPool,
    /// This instance's database: what it has.
    pub instance: &'a PgPool,
    /// Where pip and the environment are.
    pub paths: &'a Paths,
}

/// An operation that failed: why, and whether it had begun to change
/// the environment, which is then rebuilt before it is used again.
/// Rule 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    /// Why.
    pub why: String,
    /// Whether the environment may differ from the database.
    pub dirty: bool,
}

/// A failure before the environment was touched.
fn clean(why: String) -> Failed {
    Failed { why, dirty: false }
}

/// A failure after the environment was touched.
fn dirty(why: String) -> Failed {
    Failed { why, dirty: true }
}

/// Make the environment anew from the instance's database: rule 2.
pub async fn rebuild(work: &Work<'_>) -> Result<(), String> {
    unpack(work, &store::installed(work.instance).await?).await
}

/// Make the environment anew, with exactly `installed` in it: rule 2.
/// Every wheel is read from the image's database.
async fn unpack(work: &Work<'_>, installed: &[Installed]) -> Result<(), String> {
    pip::make(work.paths).await?;
    if installed.is_empty() {
        return Ok(());
    }
    let folder = work.paths.scratch("unpack").await?;
    let unpacked = async {
        let mut wheels = Vec::with_capacity(installed.len());
        for package in installed {
            let wheel = folder.join(&package.filename);
            store::fetch(work.image, &package.sha256, &wheel).await?;
            wheels.push(wheel);
        }
        pip::install(work.paths, &wheels).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&folder).await;
    unpacked
}

/// What is installed once `planned` is: each planned package in the
/// place of the one of its name, or beside the rest. A wheel pip gave
/// no hash for is not one this tool keeps.
fn merged(installed: &[Installed], planned: &[Planned]) -> Result<Vec<Installed>, String> {
    let mut after: BTreeMap<String, Installed> = installed.iter().map(|package| (package.name.clone(), package.clone())).collect();
    for package in planned {
        let sha256 = package.sha256.clone().ok_or_else(|| format!("pip said no SHA-256 of the wheel of {}, and a wheel is kept by it", package.shown))?;
        after.insert(package.name.clone(), Installed { name: package.name.clone(), shown: package.shown.clone(), version: package.version.clone(), sha256, filename: package.filename.clone(), requires: package.requires.clone() });
    }
    Ok(after.into_values().collect())
}

/// What an install changed: `added`, the packages that were not
/// installed, and `changed`, the ones that were at another version.
fn changes(installed: &[Installed], planned: &[Planned]) -> Value {
    let before: BTreeMap<&str, &Installed> = installed.iter().map(|package| (package.name.as_str(), package)).collect();
    let mut planned: Vec<&Planned> = planned.iter().collect();
    planned.sort_by(|one, other| one.name.cmp(&other.name));
    let (mut added, mut changed) = (Vec::new(), Vec::new());
    for package in planned {
        match before.get(package.name.as_str()) {
            None => added.push(json!({ "name": package.shown, "version": package.version })),
            Some(was) => changed.push(json!({ "name": package.shown, "from": was.version, "to": package.version })),
        }
    }
    json!({ "added": added, "changed": changed })
}

/// The wheels of `planned`, as files in `folder`: each read from the
/// image's database where it is there, and otherwise fetched from the
/// index, checked, and kept. Rule 4.
async fn wheels(work: &Work<'_>, planned: &[Planned], folder: &std::path::Path) -> Result<Vec<PathBuf>, String> {
    let hashes: Vec<String> = planned.iter().filter_map(|package| package.sha256.clone()).collect();
    let held: BTreeSet<String> = store::held(work.image, &hashes).await?.into_iter().collect();
    let has = |package: &Planned| package.sha256.as_ref().is_some_and(|sha256| held.contains(sha256));
    let missing: Vec<Planned> = planned.iter().filter(|package| !has(package)).cloned().collect();
    pip::download(work.paths, &missing, folder).await?;
    let mut files = Vec::with_capacity(planned.len());
    for package in planned {
        let (wheel, sha256) = (folder.join(&package.filename), package.sha256.clone().unwrap_or_default());
        if has(package) {
            store::fetch(work.image, &sha256, &wheel).await?;
        } else {
            // What was fetched is what was resolved, or it is not kept.
            let (fetched, _) = store::digest(&wheel).await.map_err(|why| format!("pip fetched no wheel named {} for {}: {why}", package.filename, package.shown))?;
            if fetched != sha256 {
                return Err(format!("the wheel fetched for {} is not the one that was resolved: its SHA-256 is {fetched}, and {sha256} was resolved", package.shown));
            }
            store::keep(work.image, &sha256, &package.filename, &wheel).await?;
        }
        files.push(wheel);
    }
    Ok(files)
}

/// `pip_install`: rules 1 to 5. The answer is `added` and `changed`.
pub async fn install(work: &Work<'_>, parameters: Install) -> Result<Value, Failed> {
    if parameters.packages.is_empty() {
        return Err(clean("`packages` names at least one package to install".to_string()));
    }
    let mut asked = BTreeMap::new();
    for text in &parameters.packages {
        let requirement = requirement::parse(text).map_err(clean)?;
        if let Some(twice) = asked.insert(requirement.name.clone(), requirement) {
            return Err(clean(format!("the package {} is asked for twice: say it once, with every version it must meet, as `{}>=1,<2`", twice.name, twice.name)));
        }
    }
    let (requested, installed) = (store::requested(work.instance).await.map_err(clean)?, store::installed(work.instance).await.map_err(clean)?);
    // Rule 5: everything asked for, with what is asked now in the place of what was asked of the same package before.
    let mut all: BTreeMap<String, Requested> = requested.into_iter().map(|one| (one.name.clone(), one)).collect();
    for requirement in asked.values() {
        all.insert(requirement.name.clone(), Requested { name: requirement.name.clone(), requirement: requirement.written.clone() });
    }
    let requested: Vec<Requested> = all.into_values().collect();
    let requirements: Vec<String> = requested.iter().map(|one| one.requirement.clone()).collect();
    // An upgrade moves the packages named, and holds every other where it is.
    let pinned: Vec<String> = match parameters.upgrade {
        true => installed.iter().filter(|package| !asked.contains_key(&package.name)).map(|package| format!("{}=={}", package.shown, package.version)).collect(),
        false => Vec::new(),
    };
    let planned = pip::resolve(work.paths, &installed, &requirements, &pinned, parameters.upgrade).await.map_err(clean)?;
    let after = merged(&installed, &planned).map_err(clean)?;
    if !planned.is_empty() {
        let folder = work.paths.scratch("install").await.map_err(clean)?;
        let fetched = wheels(work, &planned, &folder).await;
        // Rule 2: beside what is there where every one is new, and
        // otherwise the environment anew, as what it is to be.
        let moved = planned.iter().any(|package| installed.iter().any(|was| was.name == package.name));
        let done = match fetched {
            Ok(_) if moved => unpack(work, &after).await.map_err(dirty),
            Ok(files) => pip::install(work.paths, &files).await.map_err(dirty),
            Err(why) => Err(clean(why)),
        };
        let _ = tokio::fs::remove_dir_all(&folder).await;
        done?;
    }
    // Rule 3: the answer follows this.
    store::replace(work.instance, &requested, &after).await.map_err(|why| Failed { why, dirty: !planned.is_empty() })?;
    Ok(changes(&installed, &planned))
}

/// Everything the requirements `requested` need of what is
/// `installed`, by normalized name: what an uninstall leaves. pip
/// works it out, from the installed wheels alone.
async fn needed(work: &Work<'_>, requested: &[Requested], installed: &[Installed]) -> Result<BTreeSet<String>, String> {
    let versions: BTreeMap<&str, &str> = installed.iter().map(|package| (package.name.as_str(), package.version.as_str())).collect();
    let mut requirements = Vec::with_capacity(requested.len());
    for one in requested {
        if let Some(version) = versions.get(one.name.as_str()) {
            requirements.push(requirement::parse(&one.requirement)?.pinned(version));
        }
    }
    if requirements.is_empty() {
        return Ok(BTreeSet::new());
    }
    let folder = work.paths.scratch("needed").await?;
    let resolved = async {
        for package in installed {
            store::fetch(work.image, &package.sha256, &folder.join(&package.filename)).await?;
        }
        pip::closure(work.paths, &requirements, &folder).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&folder).await;
    Ok(resolved?.into_iter().collect())
}

/// Why `names` cannot all be uninstalled, if they cannot: each that
/// something staying still requires, with what requires it. Rule 6.
/// `staying` is what is still needed once they are no longer asked
/// for.
fn required(names: &BTreeSet<String>, staying: &BTreeSet<String>, installed: &[Installed]) -> Option<String> {
    let mut held = Vec::new();
    for name in names.iter().filter(|name| staying.contains(*name)) {
        let by: Vec<&str> = installed.iter().filter(|package| staying.contains(&package.name) && package.name != *name && package.requires.iter().any(|requirement| requirement::required(requirement) == *name)).map(|package| package.shown.as_str()).collect();
        held.push(match by.is_empty() {
            true => format!("{name} is still required by what stays"),
            false => format!("{name} is still required by {}", by.join(", ")),
        });
    }
    (!held.is_empty()).then(|| format!("{}. Nothing was uninstalled: uninstall what requires it too, or leave it", held.join("; ")))
}

/// `pip_uninstall`: rules 1 to 3, 6 and 7. The answer is `removed`.
pub async fn uninstall(work: &Work<'_>, parameters: Uninstall) -> Result<Value, Failed> {
    if parameters.packages.is_empty() {
        return Err(clean("`packages` names at least one package to uninstall".to_string()));
    }
    let mut names = BTreeSet::new();
    for text in &parameters.packages {
        names.insert(requirement::name(text).map_err(clean)?);
    }
    let (requested, installed) = (store::requested(work.instance).await.map_err(clean)?, store::installed(work.instance).await.map_err(clean)?);
    // Rule 6: every name is one that is installed.
    let absent: Vec<&str> = names.iter().filter(|name| !installed.iter().any(|package| package.name == **name)).map(String::as_str).collect();
    if !absent.is_empty() {
        return Err(clean(format!("not installed: {}. Nothing was uninstalled: `pip_list` lists what is installed", absent.join(", "))));
    }
    let requested: Vec<Requested> = requested.into_iter().filter(|one| !names.contains(&one.name)).collect();
    let staying = needed(work, &requested, &installed).await.map_err(clean)?;
    // Rule 6: and none of them is still required.
    if let Some(why) = required(&names, &staying, &installed) {
        return Err(clean(why));
    }
    // Rule 7.
    let (after, removed): (Vec<Installed>, Vec<Installed>) = installed.into_iter().partition(|package| staying.contains(&package.name));
    // Rule 2: the environment anew, with what stays.
    unpack(work, &after).await.map_err(dirty)?;
    // Rule 3: the answer follows this.
    store::replace(work.instance, &requested, &after).await.map_err(dirty)?;
    Ok(json!({ "removed": removed.iter().map(|package| json!({ "name": package.shown, "version": package.version })).collect::<Vec<_>>() }))
}

/// `pip_list`: a page of this instance's packages, by normalized name,
/// as `packages`, with `more_before` and `more_after`. Each has its
/// `name`, its `version`, and whether it was asked for: `requested`,
/// with the `requirement` it was asked for by.
pub async fn list(instance: &PgPool, parameters: List) -> Result<Value, String> {
    let (requested, installed) = (store::requested(instance).await?, store::installed(instance).await?);
    listed(&requested, installed, &parameters)
}

/// The page of `installed` that `parameters` ask for.
fn listed(requested: &[Requested], installed: Vec<Installed>, parameters: &List) -> Result<Value, String> {
    let asked_for: BTreeMap<&str, &str> = requested.iter().map(|one| (one.name.as_str(), one.requirement.as_str())).collect();
    // A cursor is a name, however it is written.
    let (after, before) = (parameters.after.as_deref().map(normalized), parameters.before.as_deref().map(normalized));
    let asked = Asked { after: after.as_deref(), before: before.as_deref(), count: parameters.count };
    let (page, more_before, more_after) = page::cut(installed, asked, |sorted, cursor| page::by_key(sorted, cursor, |package| package.name.as_str()))?;
    let packages = page
        .iter()
        .map(|package| {
            let mut stated = Map::new();
            stated.insert("name".to_string(), json!(package.name));
            stated.insert("version".to_string(), json!(package.version));
            let requirement = asked_for.get(package.name.as_str());
            stated.insert("requested".to_string(), json!(requirement.is_some()));
            if let Some(requirement) = requirement {
                stated.insert("requirement".to_string(), json!(requirement));
            }
            Value::Object(stated)
        })
        .collect();
    Ok(page::answered("packages", packages, more_before, more_after))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(name: &str, version: &str, requires: &[&str]) -> Installed {
        Installed { name: normalized(name), shown: name.to_string(), version: version.to_string(), sha256: format!("hash-of-{name}-{version}"), filename: format!("{name}-{version}-py3-none-any.whl"), requires: requires.iter().map(|one| one.to_string()).collect() }
    }

    fn plan(name: &str, version: &str) -> Planned {
        Planned { name: normalized(name), shown: name.to_string(), version: version.to_string(), filename: format!("{name}-{version}-py3-none-any.whl"), sha256: Some(format!("hash-of-{name}-{version}")), requires: Vec::new() }
    }

    #[test]
    fn the_parameters_are_read() {
        let install: Install = serde_json::from_value(json!({ "packages": ["requests"] })).expect("an install");
        assert!(!install.upgrade);
        assert!(serde_json::from_value::<Install>(json!({ "packages": ["requests"], "upgrade": true })).is_ok());
        assert!(serde_json::from_value::<Install>(json!({})).is_err());
        assert!(serde_json::from_value::<Install>(json!({ "packages": ["requests"], "index_url": "https://example.com" })).is_err());
        assert!(serde_json::from_value::<Uninstall>(json!({ "packages": ["requests", "idna"] })).is_ok());
        assert!(serde_json::from_value::<Uninstall>(json!({ "packages": "requests" })).is_err());
        assert!(serde_json::from_value::<List>(json!({})).is_ok());
        assert!(serde_json::from_value::<List>(json!({ "after": "idna", "before": "urllib3", "count": 5 })).is_ok());
        assert!(serde_json::from_value::<List>(json!({ "outdated": true })).is_err());
    }

    #[test]
    fn what_is_installed_after_is_each_planned_package_in_its_place() {
        let before = vec![package("idna", "3.20", &[]), package("requests", "2.34.2", &["idna<4,>=2.5"])];
        let planned = vec![plan("urllib3", "2.8.0"), plan("idna", "3.21")];
        let after = merged(&before, &planned).expect("merged");
        assert_eq!(after.iter().map(|package| format!("{} {}", package.name, package.version)).collect::<Vec<_>>(), ["idna 3.21", "requests 2.34.2", "urllib3 2.8.0"]);
        assert_eq!(after[0].sha256, "hash-of-idna-3.21");
        assert_eq!(changes(&before, &planned), json!({ "added": [{ "name": "urllib3", "version": "2.8.0" }], "changed": [{ "name": "idna", "from": "3.20", "to": "3.21" }] }));
        // Nothing planned changes nothing.
        assert_eq!((merged(&before, &[]).expect("merged"), changes(&before, &[])), (before.clone(), json!({ "added": [], "changed": [] })));
        // A wheel with no hash said of it is not one that is kept.
        assert!(merged(&before, &[Planned { sha256: None, ..plan("x", "1.0") }]).is_err());
    }

    #[test]
    fn what_something_staying_requires_is_not_uninstalled() {
        let installed = vec![package("idna", "3.21", &[]), package("requests", "2.34.2", &["idna<4,>=2.5", "urllib3<3,>=1.26"]), package("urllib3", "2.8.0", &[]), package("HTTPX", "0.28.1", &["idna"])];
        let set = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<BTreeSet<String>>();
        // Nothing that stays needs it.
        assert_eq!(required(&set(&["requests"]), &set(&["httpx", "idna"]), &installed), None);
        // What stays needs it, and the answer says what.
        let why = required(&set(&["idna"]), &set(&["httpx", "idna", "requests", "urllib3"]), &installed).expect("held");
        assert!(why.contains("idna is still required by requests, HTTPX") && why.contains("Nothing was uninstalled"), "{why}");
        // Each that is held is said.
        let why = required(&set(&["idna", "urllib3"]), &set(&["idna", "requests", "urllib3"]), &installed).expect("held");
        assert!(why.contains("idna is still required by requests") && why.contains("urllib3 is still required by requests"), "{why}");
    }

    #[test]
    fn packages_are_listed_by_normalized_name() {
        let installed = vec![package("certifi", "2025.11.12", &[]), package("idna", "3.21", &[]), package("requests", "2.34.2", &[]), package("Typing_Extensions", "4.12.2", &[])];
        let requested = vec![Requested { name: "requests".to_string(), requirement: "requests>=2".to_string() }];
        let names = |answer: &Value| answer["packages"].as_array().expect("packages").iter().map(|package| package["name"].as_str().expect("a name").to_string()).collect::<Vec<_>>();
        let all = listed(&requested, installed.clone(), &List::default()).expect("a page");
        assert_eq!(names(&all), ["certifi", "idna", "requests", "typing-extensions"]);
        assert_eq!(all["packages"][2], json!({ "name": "requests", "version": "2.34.2", "requested": true, "requirement": "requests>=2" }));
        assert_eq!(all["packages"][1], json!({ "name": "idna", "version": "3.21", "requested": false }));
        assert_eq!((all["more_before"].clone(), all["more_after"].clone()), (json!(false), json!(false)));
        // A page, and the next; a cursor is a name however it is written.
        let first = listed(&requested, installed.clone(), &List { count: Some(2), ..List::default() }).expect("a page");
        assert_eq!((names(&first), first["more_after"].clone()), (vec!["certifi".to_string(), "idna".to_string()], json!(true)));
        let next = listed(&requested, installed.clone(), &List { after: Some("IDNA".to_string()), ..List::default() }).expect("a page");
        assert_eq!((names(&next), next["more_before"].clone()), (vec!["requests".to_string(), "typing-extensions".to_string()], json!(true)));
        let before = listed(&requested, installed.clone(), &List { before: Some("Typing.Extensions".to_string()), count: Some(1), ..List::default() }).expect("a page");
        assert_eq!(names(&before), ["requests"]);
        assert!(listed(&requested, installed, &List { count: Some(0), ..List::default() }).is_err());
    }

    /// The whole of it, with a real pip and real databases: run with
    /// `SORCERER_TEST_PIP` set to a Python that has pip, and
    /// `SORCERER_TEST_POSTGRES` to the URL of a server whose `postgres`
    /// database may be used to make others. It reaches the index.
    /// Without both, nothing is tested here.
    #[test]
    fn packages_are_installed_kept_once_listed_removed_and_unpacked_again() {
        let (Ok(python), Ok(url)) = (std::env::var("SORCERER_TEST_PIP"), std::env::var("SORCERER_TEST_POSTGRES")) else { return };
        tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime").block_on(async {
            let admin = PgPool::connect(&format!("{url}/postgres")).await.expect("the server");
            let tag = std::process::id();
            let names = [format!("sorcerer_e2e_image_{tag}"), format!("sorcerer_e2e_one_{tag}"), format!("sorcerer_e2e_two_{tag}")];
            let mut pools = Vec::new();
            for (at, name) in names.iter().enumerate() {
                sqlx::query(sqlx::AssertSqlSafe(format!("create database {name}"))).execute(&admin).await.expect("a database");
                let pool = PgPool::connect(&format!("{url}/{name}")).await.expect("a database");
                let statements: &[&str] = if at == 0 { &[store::WHEELS, store::PIECES, store::UNCOMPRESSED] } else { &[store::REQUESTED, store::INSTALLED] };
                for statement in statements {
                    sqlx::query(*statement).execute(&pool).await.expect("a table");
                }
                pools.push(pool);
            }
            let home = std::env::temp_dir().join(format!("sorcerer-e2e-{tag}"));
            let (one_paths, two_paths) = (Paths { python: PathBuf::from(&python), home: home.join("one"), ..Paths::default() }, Paths { python: PathBuf::from(&python), home: home.join("two"), ..Paths::default() });
            let one = Work { image: &pools[0], instance: &pools[1], paths: &one_paths };
            let two = Work { image: &pools[0], instance: &pools[2], paths: &two_paths };
            let site = |paths: &Paths, name: &str| pip::site(&paths.environment()).is_some_and(|packages| packages.join(name).is_dir());
            let wheels = || async { sqlx::query_scalar::<_, i64>("select count(*) from wheels").fetch_one(&pools[0]).await.expect("counted") };

            // An instance with nothing has an empty environment.
            rebuild(&one).await.expect("built");
            assert_eq!(list(one.instance, List::default()).await.expect("listed")["packages"], json!([]));

            // One package, with what it requires: installed, kept, and listed.
            let installed = install(&one, Install { packages: vec!["requests==2.32.3".to_string()], upgrade: false }).await.expect("installed");
            let added: Vec<&str> = installed["added"].as_array().expect("added").iter().map(|package| package["name"].as_str().expect("a name")).collect();
            assert!(added.contains(&"requests") && added.contains(&"idna") && added.contains(&"certifi"), "{added:?}");
            assert!(site(&one_paths, "requests") && site(&one_paths, "idna"));
            let listed = list(one.instance, List::default()).await.expect("listed");
            let of = |name: &str| listed["packages"].as_array().expect("packages").iter().find(|package| package["name"] == name).cloned().expect(name);
            assert_eq!(of("requests"), json!({ "name": "requests", "version": "2.32.3", "requested": true, "requirement": "requests==2.32.3" }));
            assert_eq!(of("idna")["requested"], json!(false));
            let kept = wheels().await;
            assert_eq!(kept as usize, added.len());

            // Asked for again, nothing changes and nothing is fetched.
            let again = install(&one, Install { packages: vec!["requests==2.32.3".to_string()], upgrade: false }).await.expect("installed");
            assert_eq!((again, wheels().await), (json!({ "added": [], "changed": [] }), kept));

            // Another instance installs a package the first has a part of: the shared wheel is kept once.
            rebuild(&two).await.expect("built");
            let other = install(&two, Install { packages: vec!["idna".to_string()], upgrade: false }).await.expect("installed");
            assert_eq!(other["added"].as_array().map(Vec::len), Some(1));
            let idna = other["added"][0]["version"].as_str().expect("a version").to_string();
            // It has its own set, and the first instance's is not its.
            assert_eq!(list(two.instance, List::default()).await.expect("listed")["packages"], json!([{ "name": "idna", "version": idna, "requested": true, "requirement": "idna" }]));
            assert!(!site(&two_paths, "requests"));

            // What something staying requires is not uninstalled, and nothing is.
            let held = uninstall(&one, Uninstall { packages: vec!["idna".to_string()] }).await.expect_err("held");
            assert!(held.why.contains("still required by requests") && !held.dirty, "{}", held.why);
            let absent = uninstall(&one, Uninstall { packages: vec!["requests".to_string(), "nothing-of-this-name".to_string()] }).await.expect_err("absent");
            assert!(absent.why.contains("not installed: nothing-of-this-name") && site(&one_paths, "requests"), "{}", absent.why);

            // A second package asked for, which the first requires: it is then asked for, and nothing is fetched.
            install(&one, Install { packages: vec!["certifi".to_string()], upgrade: false }).await.expect("installed");
            assert_eq!(wheels().await, if idna == of("idna")["version"] { kept } else { kept + 1 });

            // Uninstalling the first removes what only it required, and leaves what is still asked for.
            let removed = uninstall(&one, Uninstall { packages: vec!["Requests".to_string()] }).await.expect("removed");
            let gone: Vec<&str> = removed["removed"].as_array().expect("removed").iter().map(|package| package["name"].as_str().expect("a name")).collect();
            assert!(gone.contains(&"requests") && gone.contains(&"idna") && gone.contains(&"urllib3") && !gone.contains(&"certifi"), "{gone:?}");
            assert!(!site(&one_paths, "requests") && !site(&one_paths, "idna") && site(&one_paths, "certifi"));
            let left = list(one.instance, List::default()).await.expect("listed");
            assert_eq!(left["packages"].as_array().map(Vec::len), Some(1));
            assert_eq!((left["packages"][0]["name"].clone(), left["packages"][0]["requested"].clone()), (json!("certifi"), json!(true)));
            // The other instance is as it was, and the wheels are all still kept.
            assert!(site(&two_paths, "idna"));
            assert!(wheels().await >= kept);

            // A new container: the environment is gone, and is made again from the databases alone.
            tokio::fs::remove_dir_all(&home).await.expect("removed");
            rebuild(&one).await.expect("rebuilt");
            rebuild(&two).await.expect("rebuilt");
            assert!(site(&one_paths, "certifi") && !site(&one_paths, "requests") && site(&two_paths, "idna"));

            // A version that is moved: the environment is made anew with it, and has it once.
            let moved = install(&two, Install { packages: vec!["idna==3.6".to_string()], upgrade: false }).await.expect("installed");
            assert_eq!(moved, json!({ "added": [], "changed": [{ "name": "idna", "from": idna, "to": "3.6" }] }));
            let said = |paths: &Paths| std::fs::read_dir(pip::site(&paths.environment()).expect("packages")).expect("read").flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).filter(|name| name.ends_with(".dist-info")).collect::<Vec<_>>();
            assert_eq!(said(&two_paths), ["idna-3.6.dist-info"]);

            // What pip is told to work on holds what is installed, and no code: a folder for each package, with its metadata alone.
            for (work, paths, count) in [(&one, &one_paths, 1), (&two, &two_paths, 1)] {
                // It is written before each resolving, from the database.
                pip::known(paths, &store::installed(work.instance).await.expect("installed")).await.expect("known");
                let shadow = pip::site(&paths.shadow()).expect("the shadow");
                let held: Vec<PathBuf> = std::fs::read_dir(&shadow).expect("read").flatten().map(|entry| entry.path()).collect();
                assert_eq!(held.len(), count, "{held:?}");
                for folder in held {
                    assert!(folder.extension().is_some_and(|extension| extension == "dist-info"), "{}", folder.display());
                    let inside: Vec<_> = std::fs::read_dir(&folder).expect("read").flatten().map(|entry| entry.file_name()).collect();
                    assert_eq!(inside, ["METADATA"], "{}", folder.display());
                }
            }

            // What has no wheel, or is no package, fails, and changes nothing.
            let none = install(&one, Install { packages: vec!["this-package-does-not-exist-zzz".to_string()], upgrade: false }).await.expect_err("none");
            assert!(none.why.contains("this-package-does-not-exist-zzz") && !none.dirty, "{}", none.why);
            assert_eq!(list(one.instance, List::default()).await.expect("listed")["packages"].as_array().map(Vec::len), Some(1));

            for pool in &pools {
                pool.close().await;
            }
            for name in &names {
                let _ = sqlx::query(sqlx::AssertSqlSafe(format!("drop database {name} with (force)"))).execute(&admin).await;
            }
            let _ = tokio::fs::remove_dir_all(&home).await;
        });
    }
}
