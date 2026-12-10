//! The MCP server at `/mcp`: the tools an agent calls.
//!
//! To add a tool: a parameters type, an entry in [`NAMES`] and in
//! [`all`], and an arm in [`call`].

use std::sync::Arc;

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::NAME;
use crate::packages::{self, Failed};
use crate::state::Shared;

/// Every tool's name, in the order they are listed.
pub const NAMES: [&str; 3] = ["pip_install", "pip_list", "pip_uninstall"];

/// Every tool, as `tools/list` states them.
///
/// A description is what an agent reads to decide whether to call the
/// tool and how: say what it does, what it answers and what it keeps.
pub fn all() -> Vec<Tool> {
    vec![
        tool::<packages::Install>(
            "pip_install",
            "Install Python packages for this agent, from PyPI. `packages` are requirements as pip writes them: a name, with optional extras and an optional version, as `requests`, `numpy>=2,<3` or `httpx[http2]`. \
             Everything this agent ever asked for is resolved together, so a package installed before is not broken by one installed now, and a version that is installed and still allowed is kept. `upgrade` moves the named packages to the newest version every requirement allows. \
             Only wheels are installed, and nothing is built: a package with no wheel for this platform, which is Alpine Linux and so `musllinux`, or pure Python, fails, and nothing is changed. A URL, a file, an option and a direct reference are refused. \
             Answers `added`, the packages newly installed, what the named ones require among them, each with its `name` and `version`; and `changed`, the ones moved to another version, each with `from` and `to`. \
             What is installed stays installed for this agent, from one run to the next, and is this agent's alone. The call answers once that is kept.",
        ),
        tool::<packages::List>(
            "pip_list",
            "The Python packages installed for this agent, and no other's, as `packages`, by name: each with its `name`, its `version`, and `requested`, whether this agent asked for it or it came because another package requires it; one asked for has `requirement`, what it was asked for by. \
             `count` is how many to answer at most, 50 where absent. `more_after` says there are more: ask again with `after` the last `name` answered. `before` asks for the page that ends just before one.",
        ),
        tool::<packages::Uninstall>(
            "pip_uninstall",
            "Uninstall Python packages of this agent's. `packages` are their names. It is all or nothing: where any of them is not installed, or is still required by a package that stays, nothing is uninstalled, and the error says which and what requires it. \
             A package that only the uninstalled ones required is removed with them. Answers `removed`, every package that was removed, each with its `name` and `version`. The call answers once that is kept.",
        ),
    ]
}

/// What an operation on the environment came to, with the environment
/// let go: one that failed part way leaves it to be built again.
fn ended(held: crate::state::Held<'_>, outcome: Result<Value, Failed>) -> Result<Value, String> {
    match outcome {
        Ok(value) => {
            held.left(true);
            Ok(value)
        }
        Err(failed) => {
            held.left(!failed.dirty);
            Err(failed.why)
        }
    }
}

/// Call the tool `name` with `arguments`. A tool's own failure is its
/// error result, for the agent to read.
async fn call(state: &Shared, name: &str, arguments: JsonObject) -> CallToolResult {
    let outcome = async {
        Ok(match name {
            "pip_install" => {
                let parameters: packages::Install = parameters(arguments)?;
                let (held, work) = state.ready().await?;
                ended(held, packages::install(&work, parameters).await)?
            }
            "pip_uninstall" => {
                let parameters: packages::Uninstall = parameters(arguments)?;
                let (held, work) = state.ready().await?;
                ended(held, packages::uninstall(&work, parameters).await)?
            }
            // What is listed is what the database says, whether or not
            // it is unpacked yet.
            "pip_list" => packages::list(state.store.instance(&state.client).await?, parameters(arguments)?).await?,
            _ => return Err(format!("there is no tool named {name}")),
        })
    }
    .await;
    match outcome {
        Ok(Value::String(said)) => CallToolResult::success(vec![ContentBlock::text(said)]),
        Ok(value) => CallToolResult::structured(value),
        Err(why) => CallToolResult::error(vec![ContentBlock::text(why)]),
    }
}

/// A tool, its input schema the JSON Schema of its parameters.
fn tool<P: JsonSchema>(name: &'static str, description: &'static str) -> Tool {
    let schema = serde_json::to_value(schemars::schema_for!(P)).ok().and_then(|value| value.as_object().cloned()).unwrap_or_default();
    Tool::new(name, description, Arc::new(schema))
}

/// The call's arguments, read as the tool's parameters.
fn parameters<P: DeserializeOwned>(arguments: JsonObject) -> Result<P, String> {
    serde_json::from_value(Value::Object(arguments)).map_err(|error| format!("the parameters are not what this tool takes: {error}"))
}

/// The MCP server: one for each session the proxy opens, all sharing
/// the container's state.
#[derive(Clone)]
pub struct Server(pub Shared);

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(Implementation::new(NAME, env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(&self, _request: Option<PaginatedRequestParams>, _context: RequestContext<RoleServer>) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(all()))
    }

    async fn call_tool(&self, request: CallToolRequestParams, _context: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        if !NAMES.contains(&request.name.as_ref()) {
            return Err(ErrorData::invalid_params(format!("there is no tool named {}", request.name), None));
        }
        Ok(CallToolResponse::from(call(&self.0, &request.name, request.arguments.clone().unwrap_or_default()).await))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_is_a_tool_and_no_description_breaks_a_line() {
        let all = all();
        assert_eq!(all.iter().map(|tool| tool.name.as_ref()).collect::<Vec<_>>(), NAMES);
        for tool in &all {
            let description = tool.description.as_deref().unwrap_or_default();
            assert!(!description.is_empty() && !description.contains('\n') && !description.contains("  "), "{}", tool.name);
        }
    }
}
