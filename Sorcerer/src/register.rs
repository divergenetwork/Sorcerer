//! `POST /register`: the registration, once, and what the tool asks of
//! the daemon.

use std::sync::OnceLock;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use diverge_sdk::container_proxy::inside::register::request::Request;
use diverge_sdk::container_proxy::inside::register::response::Response;
use diverge_sdk::shared::permission::{Grant, agents};
use serde_json::{Value, json};

use crate::arguments::Arguments;
use crate::state::Shared;

/// The one registration: the request, and its arguments as read.
static REGISTERED: OnceLock<(Request, Arguments)> = OnceLock::new();

/// What the tool asks of the daemon: to use the tools of the agents
/// it is attached to, as each of them, which is how a script reaches
/// the tools of the agent that ran it. See [`agent`](crate::agent).
/// It reaches no agent it is not attached to, and nothing else of an
/// agent's. Installing a package uses the tool's own databases and
/// the network, and no grant.
fn permissions() -> Vec<Grant> {
    vec![Grant::Agents(agents::Permission::Over { actions: vec![agents::Over::Connect], within: agents::Within::Attached })]
}

/// `POST /register`. The rules:
///
/// 1. Arguments that are not [`Arguments`] are `400`, with why: this
///    is the only check of them there is, and what it says is what a
///    person reads as the tool's start error.
/// 2. A second registration is `409`, whatever it carries.
/// 3. Otherwise `200`, with [`permissions`]. A tool declares no
///    dependencies.
pub async fn register(State(state): State<Shared>, Json(request): Json<Request>) -> Result<(StatusCode, Json<Response>), (StatusCode, Json<Value>)> {
    // Rule 1.
    let arguments = serde_json::from_value::<Arguments>(request.arguments.clone()).map_err(|error| (StatusCode::BAD_REQUEST, Json(json!({ "kind": "arguments", "error": error.to_string() }))))?;
    // Rule 2.
    if REGISTERED.set((request, arguments)).is_err() {
        return Err((StatusCode::CONFLICT, Json(json!({ "kind": "registered", "error": "already registered, and it never changes" }))));
    }
    // What this instance has is unpacked from here on.
    crate::state::begin(&state);
    // Rule 3.
    Ok((StatusCode::OK, Json(Response { dependencies: Vec::new(), permissions: permissions() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_asks_for_its_agents_tools_and_nothing_else() {
        assert_eq!(serde_json::to_value(permissions()).expect("the grants are JSON"), json!([{ "agents": { "actions": ["connect"], "within": "attached" } }]));
    }
}
