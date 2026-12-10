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

use std::sync::Arc;

use diverge_sdk::container_proxy::inside::Client;
use tokio::sync::{Mutex, MutexGuard};

use crate::daemon::Daemon;
use crate::packages::{self, Work};
use crate::pip::Paths;
use crate::store::Store;

/// The container's own: its client of the proxy beside it, its two
/// databases, and its environment.
#[derive(Default)]
pub struct State {
    /// The proxy, as one client: the daemon and Postgres.
    pub client: Client,
    /// The connection to the daemon, kept.
    pub daemon: Daemon,
    /// The wheels, and what this instance has.
    pub store: Store,
    /// Where pip and the environment are.
    pub paths: Paths,
    /// Whether the environment is what the database says: rules 1 and
    /// 2. Whoever holds it is the one operation at work.
    built: Mutex<bool>,
}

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
    });
}
