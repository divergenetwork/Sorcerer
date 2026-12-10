//! What every door of the program shares.

use std::sync::Arc;

use diverge_sdk::container_proxy::inside::Client;

/// The container's own: its client of the proxy beside it.
#[derive(Default)]
pub struct State {
    /// The proxy, as one client: the daemon and Postgres.
    #[allow(dead_code)] // Until the stores are here: the next commit.
    pub client: Client,
}

/// The state, shared.
pub type Shared = Arc<State>;
