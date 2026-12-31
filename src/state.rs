//! What every door of the program shares, and the one environment the
//! packages are unpacked into.
//!
//! The rules:
//!
//! 1. **One operation works on the environment at a time.** A second
//!    waits for the first.
//! 2. **The environment is built before it is used**, from the
//!    instance's database: at the start of the container, and again
//!    after an operation that began to change it and did not finish.
//!    See [`packages`](crate::packages).
//! 3. **The start begins the building, and every call that needs the
//!    environment waits for it.** Nothing else is done outside of a
//!    call, and nothing is done after a call answers.
//! 4. **The agent's files are restored before they are used**, from
//!    the instance's database, once in a container's life: the start
//!    begins that too, and a call that needs them waits for it. See
//!    [`files`](crate::files).
//! 5. **One script runs at a time, and nothing waits for one.** While
//!    a script runs, another is refused at once, and so is a change to
//!    the packages. A script may call this tool's own tools, as its
//!    agent, and a call that waited for the script to end would be
//!    one the script waits for: neither would ever end.

use std::sync::Arc;
use std::time::Instant;

use diverge_sdk::container_proxy::inside::Client;
use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard, watch};

use crate::civilization::Civilization;
use crate::files::{self, Known};
use crate::packages::{self, Work};
use crate::pip::Paths;
use crate::store::Store;

/// The container's own: its client of the proxy beside it, its two
/// databases, and its environment.
#[derive(Default)]
pub struct State {
    /// The proxy, as one client: the civilization and Postgres.
    pub client: Client,
    /// The connection to the civilization, kept.
    pub civilization: Civilization,
    /// The wheels, and what this instance has.
    pub store: Store,
    /// Where pip and the environment are.
    pub paths: Paths,
    /// Whether the environment is what the database says: rules 1 and
    /// 2. Whoever holds it is the one operation at work.
    built: Mutex<bool>,
    /// The agent's files, as this container last saw them: nothing
    /// until they are restored. Rule 4.
    files: Mutex<Option<Known>>,
    /// Since when a script is running, where one is: rule 5.
    running: watch::Sender<Option<Instant>>,
}

/// A script, running: rule 5. Let go, none is.
pub struct Running(Shared);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.send_replace(None);
    }
}

/// The account a script runs as, by its user and its group: the
/// image's `script`. The agent's files are its.
pub const ACCOUNT: (u32, u32) = (61234, 61234);

/// The state, shared.
pub type Shared = Arc<State>;

/// The environment, held by one operation: rule 1.
pub struct Held<'a>(MutexGuard<'a, bool>);

impl Held<'_> {
    /// The operation that held it ended, and left the environment as
    /// the database says, or not: rule 2.
    pub fn left(mut self, as_kept: bool) {
        *self.0 = as_kept;
    }
}

impl State {
    /// What an operation works with.
    pub async fn work(&self) -> Result<Work<'_>, String> {
        Ok(Work { image: self.store.image(&self.client).await?, instance: self.store.instance(&self.client).await?, paths: &self.paths })
    }

    /// The environment, built and held: rules 1 and 2. While it is
    /// held it is taken to differ from the database, so that an
    /// operation that is cut short leaves it to be built again.
    pub async fn ready(&self) -> Result<(Held<'_>, Work<'_>), String> {
        let mut built = self.built.lock().await;
        let work = self.work().await?;
        if !*built {
            packages::rebuild(&work).await.map_err(|why| format!("this instance's packages could not be unpacked: {why}"))?;
        }
        *built = false;
        Ok((Held(built), work))
    }
}

impl State {
    /// Why nothing may begin now, where a script is running: rule 5.
    /// `what` is what was asked for.
    pub fn idle(&self, what: &str) -> Result<(), String> {
        match *self.running.borrow() {
            Some(since) => Err(format!("a script has been running for {} seconds, and {what} while one runs: ask again when it has ended. Nothing waits for a script, since a script may itself be what asks", since.elapsed().as_secs())),
            None => Ok(()),
        }
    }

    /// Begin a script, where none is running: rule 5.
    pub fn running(self: &Arc<Self>) -> Result<Running, String> {
        let mut since = None;
        self.running.send_if_modified(|running| {
            since = *running;
            running.get_or_insert_with(Instant::now);
            since.is_none()
        });
        if let Some(since) = since {
            return Err(format!("a script has been running for {} seconds, and one runs at a time: ask again when it has ended. Nothing waits for a script, since a script may itself be what asks", since.elapsed().as_secs()));
        }
        Ok(Running(self.clone()))
    }

    /// The agent's files, restored and held: rule 4. Whoever holds
    /// them is the one that reads or saves the folder.
    pub async fn files(&self) -> Result<MappedMutexGuard<'_, Known>, String> {
        let mut files = self.files.lock().await;
        if files.is_none() {
            let instance = self.store.instance(&self.client).await?;
            *files = Some(files::restore(instance, &self.paths.files(), self.paths.account).await.map_err(|why| format!("this agent's files could not be restored: {why}"))?);
        }
        Ok(MutexGuard::map(files, |files| files.get_or_insert_with(Known::default)))
    }
}

/// Begin building the environment: rule 3. Called once the
/// registration is answered, and a moment after, since the databases
/// are not reached before it is.
pub fn begin(state: &Shared) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if let Ok((held, _)) = state.ready().await {
            held.left(true);
        }
        // Rule 4.
        let _ = state.files().await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_script_runs_at_a_time() {
        let state = Shared::default();
        assert!(state.idle("nothing").is_ok());
        let running = state.running().expect("the first");
        assert!(state.running().is_err() && state.idle("nothing").is_err());
        drop(running);
        assert!(state.idle("nothing").is_ok() && state.running().is_ok());
    }
}
