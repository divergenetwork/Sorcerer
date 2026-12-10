//! The daemon, as the tool reaches it: one connection, kept.
//!
//! The proxy beside the program carries the daemon's whole protocol
//! over one WebSocket, and any number of requests share it, each a
//! scope of its own. So the connection is dialled once and kept, and
//! not once for every call.

// What asks the daemon is the connection to an agent, which nothing
// opens yet: see `agent`.
#![allow(dead_code, reason = "used by the tool that runs a script, which is not written yet")]

use std::fmt::Display;
use std::future::Future;

use diverge_sdk::container_proxy::inside::Client;
use diverge_sdk::wire::client::handle::Handle;
use tokio::sync::Mutex;

/// The connection to the daemon: dialled on first use, and again when
/// an ask finds it gone.
#[derive(Default)]
pub struct Daemon {
    handle: Mutex<Option<Handle>>,
}

impl Daemon {
    /// The connection held, or a new one dialled. One dial at a time:
    /// callers that find none wait for the one that is dialling, and
    /// share what it made.
    async fn handle(&self, client: &Client) -> Result<Handle, String> {
        let mut held = self.handle.lock().await;
        if let Some(handle) = held.as_ref() {
            return Ok(handle.clone());
        }
        let handle = client.daemon().await.map_err(|error| format!("the daemon could not be reached: {error}"))?;
        *held = Some(handle.clone());
        Ok(handle)
    }

    /// Open a request on the daemon: `open`, handed the connection.
    /// The rules:
    ///
    /// 1. The connection kept is tried first.
    /// 2. A request that does not open on it has reached nobody: the
    ///    connection is gone. It is forgotten, a new one dialled, and
    ///    the request opened on that, once.
    /// 3. A request that does not open on a new connection is the
    ///    failure, said as `what` could not be asked.
    pub async fn open<T, E, F, O>(&self, client: &Client, what: &str, open: F) -> Result<T, String>
    where
        E: Display,
        F: Fn(Handle) -> O,
        O: Future<Output = Result<T, E>>,
    {
        // Rule 1.
        if let Ok(opened) = open(self.handle(client).await?).await {
            return Ok(opened);
        }
        // Rule 2.
        *self.handle.lock().await = None;
        // Rule 3.
        open(self.handle(client).await?).await.map_err(|error| format!("{what} could not be asked of the daemon: {error}"))
    }
}
