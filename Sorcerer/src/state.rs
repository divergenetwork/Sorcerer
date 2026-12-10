//! What every door of the program shares.

use std::sync::Arc;

use diverge_sdk::container_proxy::inside::Client;

use crate::store::Store;

/// The container's own: its client of the proxy beside it, and its
/// two databases.
#[derive(Default)]
pub struct State {
    /// The proxy, as one client: the daemon and Postgres.
    #[allow(dead_code)] // Until the tools are here.
    pub client: Client,
    /// The wheels, and what this instance has.
    #[allow(dead_code)] // Until the tools are here.
    pub store: Store,
}

/// The state, shared.
pub type Shared = Arc<State>;
