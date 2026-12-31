//! Sorcerer: the tool an agent runs Python with.
//!
//! The program is an HTTP server on the container's loopback, at the
//! port [`diverge_sdk::container_proxy::inside::port()`] names, and
//! the proxy the provider puts beside it is its only caller:
//!
//! | path | what it is | where |
//! |---|---|---|
//! | `POST /register` | the registration, once | [`register`] |
//! | `/mcp` | the MCP server: the tools an agent calls | [`mcp`] |
//!
//! `--schema` prints the JSON Schema of the arguments it takes, which
//! is the `schema` of the image's `.diverge/DIVERGE.md`.
//!
//! `--launch`, `--confined` and `--end` are not for a person: the server
//! runs itself again with them to run a script shut in, and to end one.
//! See [`confine`].
//!
//! # Listening first
//!
//! The proxy sends the registration once, the moment the container
//! starts, and a program that is not listening then has failed to
//! start. So the program listens before anything else, and whatever a
//! start has to do is begun once the registration is answered.

mod agent;
mod arguments;
mod bridge;
mod confine;
mod civilization;
mod files;
mod mcp;
mod packages;
mod page;
mod pip;
mod register;
mod requirement;
mod run;
mod state;
mod store;

use std::io::Write as _;
use std::sync::Arc;

use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};

use crate::arguments::Arguments;
use crate::state::State;

/// The image's name, as its MCP server states it. The same as `name`
/// in `.diverge/DIVERGE.md`.
const NAME: &str = "sorcerer";

/// What a launcher that could not run its script exits with: the
/// script never ran.
pub const UNCONFINED: i32 = 125;

/// The program: the server; on `--schema`, the schema; or a launcher.
fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments.as_slice() {
        [] => {}
        ["--schema"] => return schema(),
        // Before any thread is made: what confines a process confines
        // the thread that asks, and there is to be one.
        #[cfg(target_os = "linux")]
        ["--launch", order] => match confine::launch(order) {
            Ok(code) => std::process::exit(code),
            Err(why) => unconfined(&why),
        },
        #[cfg(target_os = "linux")]
        ["--end", account] => match account.parse().map_err(|_| format!("{account} is no account")).and_then(confine::end) {
            Ok(()) => return,
            Err(why) => {
                let _ = writeln!(std::io::stderr(), "{NAME}: {why}");
                std::process::exit(1);
            }
        },
        #[cfg(target_os = "linux")]
        ["--confined", order, alive] => unconfined(&confine::confined(order, alive)),
        _ => {
            let _ = writeln!(std::io::stderr(), "usage: {NAME} [--schema]");
            std::process::exit(2);
        }
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("the runtime could not be built");
    runtime.block_on(serve());
}

/// A script that was not run, because it could not be confined: why,
/// where the script's own output would be.
#[cfg(target_os = "linux")]
fn unconfined(why: &str) -> ! {
    let _ = writeln!(std::io::stderr(), "{NAME}: the script was not run, because it could not be confined: {why}");
    std::process::exit(UNCONFINED)
}

/// `--schema`: the JSON Schema of [`Arguments`] on stdout.
fn schema() {
    let text = serde_json::to_string_pretty(&schemars::schema_for!(Arguments)).expect("the schema is JSON");
    if let Err(error) = writeln!(std::io::stdout(), "{text}") {
        let _ = writeln!(std::io::stderr(), "{error}");
        std::process::exit(1);
    }
}

/// The server, for the container's life, bound on the loopback: the
/// proxy is the only thing that dials it, and it is beside it.
async fn serve() {
    let state = Arc::new(State::default());
    // No MCP session ends for being idle, and none for being slow to
    // begin. rmcp's defaults end a session after five minutes in which
    // neither side sent anything, and one that is not initialized in
    // time. An installation is quiet for longer than that, and the
    // only caller here is the proxy, which keeps one session for as
    // long as it needs it: a session ends when the proxy ends it, or
    // the container does.
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = None;
    sessions.session_config.init_timeout = None;
    // No limit on how long a request is: what reached the proxy is taken.
    let served = state.clone();
    let mcp = StreamableHttpService::new(move || Ok(mcp::Server(served.clone())), Arc::new(sessions), StreamableHttpServerConfig::default().with_max_request_body_bytes(usize::MAX));
    let app = axum::Router::new().route("/register", axum::routing::post(register::register)).nest_service("/mcp", mcp).layer(axum::extract::DefaultBodyLimit::disable()).with_state(state);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", diverge_sdk::container_proxy::inside::port())).await.expect("the port could not be bound");
    axum::serve(listener, app).await.expect("the server stopped unexpectedly");
}

#[cfg(test)]
mod tests {
    use diverge_sdk::shared::containers::info::Document;

    use super::*;

    /// The image's `.diverge/DIVERGE.md` is one Diverge accepts, and
    /// says what the program says: its type, its name, and the schema
    /// of its arguments. A change to [`Arguments`] fails this until the
    /// document's `schema` is what `--schema` prints.
    #[test]
    fn the_document_agrees_with_the_program() {
        let document = Document::parse(include_str!("../.diverge/DIVERGE.md"), false).expect("the document is valid");
        let document = serde_json::to_value(&document).expect("the document is JSON");
        assert_eq!(document["type"], "tool");
        assert_eq!(document["name"], NAME);
        assert_eq!(document["schema"], serde_json::to_value(schemars::schema_for!(Arguments)).expect("the schema is JSON"));
        // Each agent has a Sorcerer of its own, and so packages of its own.
        assert_eq!((document["scope"].clone(), document["mode"].clone()), (serde_json::json!("instance"), serde_json::json!("lazy")));
    }
}
