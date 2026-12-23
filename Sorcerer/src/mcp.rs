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
            "Run a Python script, and answer what it wrote and how it ended. The script is `code`, its source, or `file`, the path of a script among this agent's files; `arguments` are its `sys.argv[1:]`. `timeout_seconds` is required, from 1 to 3600: a script still running then is ended, and the answer says `timed_out`. \
             A script uses this agent's other tools with `import sorcerer`: `sorcerer.list_tools()` answers every tool as a dict with its `name`, `description` and `inputSchema`; `sorcerer.call_tool(name, arguments)` calls one and answers its result, a dict with `.text`, `.structured` and `.content`, and raises `sorcerer.ToolError` where the tool says it failed; `sorcerer.list_resources()` and `sorcerer.read_resource(uri)` do the same for resources. So one script can call many tools, loop over them, and keep only what matters. \
             A script starts in this agent's files, a folder that is kept: what it writes there is there for the next script, and is where a `file` is run from. It writes nowhere else, has no network and no input, runs no other program, and imports what `pip_install` installed. \
             Answers `exit_code`, 0 where the script ended well, or `timed_out`; `output`, what it printed and its errors together, by its first 10000 and last 20000 bytes where it is longer; `seconds`; and `files`, the paths it `added`, `changed` and `removed`. A script that fails is an answer too, with its traceback in `output`. \
             One script runs at a time: a call made while one runs is refused at once.",
        ),
        tool::<packages::Install>(
            "pip_install",
            "Install Python packages for this agent, from PyPI. `packages` are requirements as pip writes them: a name, with optional extras and an optional version, as `requests`, `numpy>=2,<3` or `httpx[http2]`. \
             Everything this agent ever asked for is resolved together, so a package installed before is not broken by one installed now, and a version that is installed and still allowed is kept. `upgrade` moves the named packages to the newest version every requirement allows. \
             Only wheels are installed, and nothing is built: a package with no wheel for this platform, which is Alpine Linux and so `musllinux`, or pure Python, fails, and nothing is changed. A URL, a file, an option and a direct reference are refused. \
             Answers `added`, the packages newly installed, what the named ones require among them, each with its `name` and `version`; and `changed`, the ones moved to another version, each with `from` and `to`. \
             What is installed stays installed for this agent, from one run to the next, and is this agent's alone. The call answers once that is kept. It is refused while a script runs.",
        ),
        tool::<packages::List>(
            "pip_list",
            "The Python packages installed for this agent, and no other's, as `packages`, by name: each with its `name`, its `version`, and `requested`, whether this agent asked for it or it came because another package requires it; one asked for has `requirement`, what it was asked for by. \
             `count` is how many to answer at most, 50 where absent. `more_after` says there are more: ask again with `after` the last `name` answered. `before` asks for the page that ends just before one.",
        ),
        tool::<packages::Uninstall>(
            "pip_uninstall",
            "Uninstall Python packages of this agent's. `packages` are their names. It is all or nothing: where any of them is not installed, or is still required by a package that stays, nothing is uninstalled, and the error says which and what requires it. \
             A package that only the uninstalled ones required is removed with them. Answers `removed`, every package that was removed, each with its `name` and `version`. The call answers once that is kept. It is refused while a script runs.",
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
