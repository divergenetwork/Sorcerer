//! The agent's tools, as the agent: what a script's requests are
//! answered from.
//!
//! Its request `agents/connect` runs MCP exchanges as an agent, where the
//! tool's authorizer allows it. It is asked once, as the connection is
//! opened, and not of each exchange in it. Each exchange is answered
//! exactly as the same one from the agent's own container is.
//!
//! The rules:
//!
//! 1. **A script uses the tools of the agent that ran it**, and no
//!    other's: the agent is the caller of the call that runs the
//!    script, as the civilization attests it, and never what the call says.
//! 2. **By the names the agent sees them by**, with the agent's own
//!    session in each tool. A tool cannot tell a call a script made
//!    from one the agent made.
//! 3. **A caller that is no agent has no tools.** An account, another
//!    tool and the public are refused.
//! 4. **The connection is the script's.** It is opened at a script's
//!    first request, so one that uses no tool opens none, and let go
//!    when the script ends. It holds the agent's container up
//!    meanwhile, and makes the agent neither active nor busy.
//! 5. **A refusal a tool's server gave is carried as it gave it**: its
//!    code, its message and its data. A failure to reach the civilization is
//!    an internal error, with why.
//! 6. **What the authorizer refused is not asked again** for the same
//!    script: its message is what every request of the script is answered.
//!    Where it could not decide it is asked once more, and whatever else
//!    failed is tried again at the script's next request.

use diverge_sdk::civilization::endpoints::agents::connect::client::execute::{ExecuteError, ExecuteHandle, execute};
use diverge_sdk::civilization::endpoints::agents::connect::client::request::Frame as Request;
use diverge_sdk::civilization::{key, reference};
use diverge_sdk::provider::endpoints::containers::client::{Answered, UnaryError};
use diverge_sdk::shared::error::Error;
use diverge_sdk::shared::mcp::attestation::{self, Caller};
use rmcp::ErrorData;
use rmcp::model::MetaObject;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::bridge::{Answers, Method};
use crate::state::{Shared, State};

/// The agent calling, from the call's `_meta`: rules 1 and 3.
pub fn calling(meta: &MetaObject) -> Result<key::Agent, String> {
    match attestation::request(meta) {
        Ok(Caller::Agent(agent)) => Ok(agent.key),
        Ok(_) => Err("a script uses the tools of the agent that runs it, and the caller is no agent".to_string()),
        Err(error) => Err(format!("the call carries no caller the civilization attested: {error}")),
    }
}

/// An agent, connected to: its tools answer through it. Rule 4:
/// dropped, the connection is let go.
pub struct Agent(ExecuteHandle);

/// What a connection came to that was not made.
enum Unmade {
    /// The authorizer refused: rule 6.
    Refused(String),
    /// The authorizer could not decide.
    Undecided(String),
    /// Anything else.
    Failed(String),
}

/// An error in the words of whoever gave it.
fn worded(error: &Error) -> String {
    error.0.as_str().map_or_else(|| error.0.to_string(), str::to_string)
}

/// The request to connect to `agent`, which says why.
fn request(agent: &key::Agent) -> Request {
    Request {
        justification: Some(format!("To use the tools of the agent {}/{} as that agent, for a Python script it is running with Sorcerer.", agent.template, agent.index)),
        agent: reference::Agent::TemplateIndex { template: agent.template.clone(), index: agent.index },
        relay: None,
    }
}

/// Connect to `agent`, once: rule 4.
async fn connect(state: &State, agent: &key::Agent) -> Result<Agent, Unmade> {
    let request = request(agent);
    state
        .civilization
        .open(&state.client, "the agent's tools", |handle| {
            let request = request.clone();
            async move {
                match execute(&handle, &request).await {
                    Ok(connected) => Ok(Ok(Agent(connected))),
                    // The civilization's own answers.
                    Err(ExecuteError::NotFound) => Ok(Err(Unmade::Failed("the civilization knows no agent that is the one calling".to_string()))),
                    Err(ExecuteError::Unauthorized) => Ok(Err(Unmade::Refused("Sorcerer is not authorized to use this agent's tools".to_string()))),
                    Err(ExecuteError::UnauthorizedWithMessage(message)) => Ok(Err(Unmade::Refused(format!("Sorcerer is not authorized to use this agent's tools: {message}")))),
                    Err(ExecuteError::UnauthorizedWithError(error)) => Ok(Err(Unmade::Undecided(format!("whether Sorcerer may use this agent's tools could not be decided by its authorizer: {}", worded(&error))))),
                    Err(ExecuteError::Civilization(error)) => Ok(Err(Unmade::Failed(format!("the civilization could not connect to the agent: {}", worded(&error))))),
                    Err(error) => Err(error),
                }
            }
        })
        .await
        .map_err(Unmade::Failed)?
}

/// Connect to `agent`: rule 6. A refusal is an answer, and is kept.
async fn connected(state: &State, agent: &key::Agent) -> Result<Result<Agent, String>, String> {
    let made = match connect(state, agent).await {
        Err(Unmade::Undecided(_)) => connect(state, agent).await,
        made => made,
    };
    match made {
        Ok(agent) => Ok(Ok(agent)),
        Err(Unmade::Refused(why)) => Ok(Err(why)),
        Err(Unmade::Undecided(why) | Unmade::Failed(why)) => Err(why),
    }
}

/// The tools of whoever called, for one script: rules 1, 3 and 4.
pub struct Tools {
    state: Shared,
    /// The agent calling, or why the caller has no tools.
    caller: Result<key::Agent, String>,
    /// The connection, once a request needed it, or the refusal of one.
    connected: tokio::sync::OnceCell<Result<Agent, String>>,
}

impl Tools {
    /// The tools of the caller the call's `_meta` names.
    pub fn of(state: Shared, meta: &MetaObject) -> Self {
        Tools { state, caller: calling(meta), connected: tokio::sync::OnceCell::new() }
    }
}

impl Answers for Tools {
    async fn answer(&self, method: Method, params: Value) -> Result<Value, ErrorData> {
        // Rule 3.
        let agent = self.caller.as_ref().map_err(|why| ErrorData::invalid_request(why.clone(), None))?;
        // Rules 4 and 6.
        match self.connected.get_or_try_init(|| connected(&self.state, agent)).await {
            Ok(Ok(agent)) => agent.answer(method, params).await,
            Ok(Err(why)) => Err(ErrorData::internal_error(why.clone(), None)),
            Err(why) => Err(ErrorData::internal_error(why, None)),
        }
    }
}

/// A method's `params`, read as what it takes.
fn read<P: DeserializeOwned>(params: Value) -> Result<P, ErrorData> {
    serde_json::from_value(params).map_err(|error| ErrorData::invalid_params(format!("the params are not what the method takes: {error}"), None))
}

/// What the civilization answered, as a `result` or an error: rule 5.
fn said<T: Serialize, A: Answered<Refusal = ErrorData>>(answer: Result<T, UnaryError<A>>) -> Result<Value, ErrorData> {
    match answer {
        Ok(result) => serde_json::to_value(result).map_err(|error| ErrorData::internal_error(format!("the answer is not JSON: {error}"), None)),
        Err(UnaryError::Refused(error)) => Err(error),
        Err(error) => Err(ErrorData::internal_error(format!("the agent's tools did not answer: {error}"), None)),
    }
}

impl Answers for Agent {
    async fn answer(&self, method: Method, params: Value) -> Result<Value, ErrorData> {
        match method {
            Method::ListTools => said(self.0.list_tools(read(params)?).await),
            Method::CallTool => said(self.0.call_tool(read(params)?).await),
            Method::ListResources => said(self.0.list_resources(read(params)?).await),
            Method::ReadResource => said(self.0.read_resource(read(params)?).await),
        }
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::{CallToolRequestParams, ErrorCode, PaginatedRequestParams, ReadResourceRequestParams};
    use serde_json::json;

    use super::*;

    #[test]
    fn params_are_read_as_mcp_states_them() {
        // A list takes none, or a cursor.
        assert!(read::<Option<PaginatedRequestParams>>(Value::Null).expect("none").is_none());
        let page = read::<Option<PaginatedRequestParams>>(json!({ "cursor": "2" })).expect("a cursor").expect("some");
        assert_eq!(page.cursor.as_deref(), Some("2"));
        // A call takes a name, with or without arguments.
        let call = read::<CallToolRequestParams>(json!({ "name": "memory_remember", "arguments": { "text": "x" } })).expect("a call");
        assert_eq!((call.name.as_ref(), call.arguments.as_ref().and_then(|arguments| arguments.get("text"))), ("memory_remember", Some(&json!("x"))));
        assert!(read::<CallToolRequestParams>(json!({ "name": "memory_list" })).expect("a call").arguments.is_none());
        assert_eq!(read::<ReadResourceRequestParams>(json!({ "uri": "memo://a" })).expect("a read").uri, "memo://a");
        // What is not that is refused as the script's own mistake.
        for wrong in [Value::Null, json!({}), json!({ "name": 1 }), json!({ "name": "x", "arguments": [1] })] {
            assert_eq!(read::<CallToolRequestParams>(wrong.clone()).expect_err("no call").code, ErrorCode::INVALID_PARAMS, "{wrong}");
        }
    }

    #[test]
    fn a_caller_that_is_no_agent_has_no_tools() {
        assert!(calling(&MetaObject::default()).is_err());
    }

    #[test]
    fn a_connection_says_which_agent_it_is_for() {
        let asked = serde_json::to_value(request(&key::Agent { template: "9f2c".to_string(), index: 3, name: Default::default() })).expect("JSON");
        assert_eq!(asked, json!({ "agent": { "template": "9f2c", "index": 3 }, "justification": "To use the tools of the agent 9f2c/3 as that agent, for a Python script it is running with Sorcerer." }));
    }
}
