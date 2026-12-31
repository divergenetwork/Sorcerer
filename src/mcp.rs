//! The MCP server at `/mcp`: the tools an agent calls.
//!
//! To add a tool: a parameters type, an entry in [`NAMES`] and in
//! [`all`], and an arm in [`call`].

use std::sync::Arc;

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, JsonObject, ListToolsResult, MetaObject, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::NAME;
use crate::agent::Tools;
use crate::packages::{self, Failed};
use crate::run;
use crate::state::Shared;

/// Every tool's name, in the order they are listed.
pub const NAMES: [&str; 4] = ["run_python", "pip_install", "pip_list", "pip_uninstall"];

/// Every tool, as `tools/list` states them.
///
/// A description is what an agent reads to decide whether to call the
/// tool and how: say what it does, what it answers and what it keeps.
pub fn all() -> Vec<Tool> {
    vec![
        tool::<run::Run>(
            "run_python",
            "Run a Python script that can use this agent's other tools, loop over them, and print only what matters. `import sorcerer`, then `sorcerer.call_tool(name, arguments)`, whose result has `.text`, `.structured` and `.content` and which raises `sorcerer.ToolError` where the tool failed; `sorcerer.list_tools()`, `sorcerer.list_resources()` and `sorcerer.read_resource(uri)`. \
             It starts in this agent's files, a folder that is kept, and writes nowhere else. It has no network and no input, runs no other program, and imports what `pip_install` installed. \
             Answers `output`, what it printed and its errors, the middle cut where it is long; `exit_code`, or `timed_out`; `seconds`; and the `files` it `added`, `changed` and `removed`. One script runs at a time: another is refused.",
        ),
        tool::<packages::Install>(
            "pip_install",
            "Install Python packages for this agent's scripts, from PyPI. They stay installed. Only wheels, for Alpine Linux (`musllinux`) or pure Python: a package with neither fails, and nothing is changed. Everything this agent asked for is resolved together, so nothing installed before is broken. \
             Answers `added`, each with its `name` and `version`, and `changed`, each with `from` and `to`. Refused while a script runs.",
        ),
        tool::<packages::List>(
            "pip_list",
            "The Python packages installed for this agent, by name: each with its `version`, whether it was `requested` or came with another, and the `requirement` it was asked for by. `more_after` says there are more: ask again with `after` the last `name`.",
        ),
        tool::<packages::Uninstall>(
            "pip_uninstall",
            "Uninstall Python packages, by their names, and those only they required. All or nothing: a package that is not installed, or that another still requires, is an error. Answers `removed`. Refused while a script runs.",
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
async fn call(state: &Shared, name: &str, arguments: JsonObject, meta: &MetaObject) -> CallToolResult {
    let outcome = async {
        Ok(match name {
            "run_python" => {
                let parameters: run::Run = parameters(arguments)?;
                // One at a time, and refused at once: nothing waits for a script.
                let running = state.running()?;
                // The environment and the files, held for as long as the script runs.
                let (held, work) = state.ready().await?;
                let mut files = state.files().await?;
                let tools = Arc::new(Tools::of(state.clone(), meta));
                let answer = run::script(work.paths, work.instance, &mut files, tools, parameters, running).await;
                // A script changes nothing of the environment: it may not write there.
                held.left(true);
                answer?
            }
            "pip_install" => {
                let parameters: packages::Install = parameters(arguments)?;
                state.idle("packages are not installed")?;
                let (held, work) = state.ready().await?;
                ended(held, packages::install(&work, parameters).await)?
            }
            "pip_uninstall" => {
                let parameters: packages::Uninstall = parameters(arguments)?;
                state.idle("packages are not uninstalled")?;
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

    async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        if !NAMES.contains(&request.name.as_ref()) {
            return Err(ErrorData::invalid_params(format!("there is no tool named {}", request.name), None));
        }
        // Who is calling, as the civilization stamped it. rmcp moves a
        // request's `_meta` into the context before the handler runs,
        // so that is where it is, unless only the request has it.
        let stamped = |meta: &MetaObject| meta.0.contains_key(diverge_sdk::shared::mcp::KEY);
        let meta = match request.meta.as_ref() {
            Some(meta) if !stamped(&context.meta.0) && stamped(&meta.0) => meta.0.clone(),
            _ => context.meta.0.clone(),
        };
        Ok(CallToolResponse::from(call(&self.0, &request.name, request.arguments.clone().unwrap_or_default(), &meta).await))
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
