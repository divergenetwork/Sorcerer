//! The bridge: what a script's library asks of the tool, and what it
//! is answered.
//!
//! A script reaches the agent's tools through the library the image
//! carries, `sorcerer`, in `python/sorcerer`, which the image has at
//! `/usr/local/lib/sorcerer`. The library holds two
//! descriptors, one it writes requests to and one it reads answers
//! from, and this is their other end.
//!
//! The rules:
//!
//! 1. **A request is one line, and so is its answer.** Each is one
//!    JSON object, as JSON-RPC 2.0 states a request and a response,
//!    ended by a line feed.
//! 2. **The methods are MCP's four**: `tools/list`, `tools/call`,
//!    `resources/list` and `resources/read`, each with the `params`
//!    MCP gives it, and answered with the `result` MCP gives it. No
//!    other method is answered: notifications are not carried yet.
//! 3. **Every request is answered once**, with its `id`: a `result`, or
//!    an `error` of a `code`, a `message` and what `data` came with it.
//!    An error a tool's server gave is carried as it gave it.
//! 4. **Requests are answered as they are done**, in any order: several
//!    may be in flight at once, and a slow one holds up no other.
//! 5. **What is no request is said, and the bridge goes on.** A line
//!    that is not JSON, or is no request, is answered with an error
//!    whose `id` is `null`. A request with no `id` asks for no answer
//!    and is given none.
//! 6. **A line longer than [`LONGEST`] ends the bridge**, said the same
//!    way: where it ends cannot be told, so nothing after it is read.
//! 7. **The bridge ends when the script's end of it closes.** What is
//!    still in flight then is let go.
//! 8. **No request has a deadline.** A call takes as long as its tool
//!    takes.

// Nothing runs a script yet, and so nothing serves a bridge but the
// tests: the tool that runs one is what comes next.
#![allow(dead_code, reason = "served by the tool that runs a script, which is not written yet")]

use std::future::Future;
use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::ErrorCode;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

/// The longest line a script may write: rule 6. A request carries a
/// call's arguments, and none is near this.
pub const LONGEST: usize = 16 * 1024 * 1024;

/// What a script may ask: rule 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `tools/list`.
    ListTools,
    /// `tools/call`.
    CallTool,
    /// `resources/list`.
    ListResources,
    /// `resources/read`.
    ReadResource,
}

impl Method {
    /// The method `name` names, where it is one of the four.
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "tools/list" => Method::ListTools,
            "tools/call" => Method::CallTool,
            "resources/list" => Method::ListResources,
            "resources/read" => Method::ReadResource,
            _ => return None,
        })
    }
}

/// Whoever answers a script's requests: the agent's tools, as the
/// agent, in [`agent`](crate::agent).
pub trait Answers: Send + Sync + 'static {
    /// The `result` of `method` with `params`, or the error: rule 3.
    fn answer(&self, method: Method, params: Value) -> impl Future<Output = Result<Value, ErrorData>> + Send;
}

/// The next line of `reader`, without its line feed; `None` at the
/// end, where a line that was never ended is dropped. Rule 6.
async fn line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    loop {
        let read = reader.fill_buf().await.map_err(|error| format!("the script could not be read: {error}"))?;
        if read.is_empty() {
            return Ok(None);
        }
        let (taken, ended) = match read.iter().position(|byte| *byte == b'\n') {
            Some(at) => (at, true),
            None => (read.len(), false),
        };
        line.extend_from_slice(&read[..taken]);
        reader.consume(taken + usize::from(ended));
        if line.len() > LONGEST {
            return Err(format!("a request is longer than {LONGEST} bytes"));
        }
        if ended {
            return Ok(Some(line));
        }
    }
}

/// An answer that is an error: rule 3.
fn refused(id: Value, error: &ErrorData) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

/// What `line` asks: its `id`, its method and its `params`. `Ok(None)`
/// where it asks for no answer, and the answer itself where it is no
/// request: rule 5.
fn asked(line: &[u8]) -> Result<Option<(Value, Method, Value)>, Value> {
    let mut request: Value = serde_json::from_slice(line).map_err(|error| refused(Value::Null, &ErrorData::parse_error(format!("the line is not JSON: {error}"), None)))?;
    let id = request.get("id").cloned().unwrap_or_default();
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Err(refused(Value::Null, &ErrorData::invalid_request("the line is no request: it names no method", None)));
    };
    if id.is_null() {
        return Ok(None);
    }
    let Some(method) = Method::named(method) else {
        return Err(refused(id, &ErrorData::new(ErrorCode::METHOD_NOT_FOUND, format!("{method} is not a method this answers: there are tools/list, tools/call, resources/list and resources/read"), None)));
    };
    Ok(Some((id, method, request.get_mut("params").map(Value::take).unwrap_or_default())))
}

/// Write one answer, whole: rule 1. A script that is gone is not told.
async fn say<W: AsyncWrite + Unpin>(writer: &Mutex<W>, answer: &Value) {
    let Ok(mut line) = serde_json::to_vec(answer) else { return };
    line.push(b'\n');
    let mut writer = writer.lock().await;
    if writer.write_all(&line).await.is_ok() {
        let _ = writer.flush().await;
    }
}

/// Serve one script: read what its library writes to `reader`, and
/// answer on `writer`, from `answers`, until the script's end closes.
/// The rules are the module's.
pub async fn serve<A, R, W>(answers: Arc<A>, reader: R, writer: W)
where
    A: Answers,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut reader = BufReader::new(reader);
    let writer = Arc::new(Mutex::new(writer));
    // Rule 7: dropped at the end, which lets go of what is in flight.
    let mut flying = JoinSet::new();
    loop {
        // Those that were answered, forgotten.
        while flying.try_join_next().is_some() {}
        let line = match line(&mut reader).await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            // Rule 6.
            Err(why) => {
                say(&writer, &refused(Value::Null, &ErrorData::invalid_request(why, None))).await;
                break;
            }
        };
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match asked(&line) {
            // Rule 4.
            Ok(Some((id, method, params))) => {
                let (answers, writer) = (answers.clone(), writer.clone());
                flying.spawn(async move {
                    let answer = match answers.answer(method, params).await {
                        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                        Err(error) => refused(id, &error),
                    };
                    say(&writer, &answer).await;
                });
            }
            Ok(None) => {}
            // Rule 5.
            Err(answer) => say(&writer, &answer).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, DuplexStream};

    use super::*;

    /// An agent that is a fake: two tools over two pages, and one
    /// resource.
    struct Fake;

    impl Answers for Fake {
        async fn answer(&self, method: Method, params: Value) -> Result<Value, ErrorData> {
            match method {
                Method::ListTools => Ok(match params["cursor"].as_str() {
                    None => json!({ "tools": [{ "name": "echo", "description": "Says it back.", "inputSchema": { "type": "object" } }], "nextCursor": "2" }),
                    Some("2") => json!({ "tools": [{ "name": "fail", "inputSchema": { "type": "object" } }] }),
                    Some(other) => return Err(ErrorData::invalid_params(format!("no page is {other}"), None)),
                }),
                Method::CallTool => match params["name"].as_str() {
                    Some("echo") => {
                        let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                        if let Some(wait) = arguments["wait"].as_u64() {
                            tokio::time::sleep(Duration::from_millis(wait)).await;
                        }
                        let mut content = vec![json!({ "type": "text", "text": "echo" })];
                        if let Some(said) = arguments["said"].as_str().filter(|said| said.len() < 100) {
                            content.push(json!({ "type": "text", "text": said }));
                        }
                        Ok(json!({ "content": content, "structuredContent": arguments, "isError": false }))
                    }
                    Some("fail") => Ok(json!({ "content": [{ "type": "text", "text": "it failed" }], "isError": true })),
                    name => {
                        let name = name.unwrap_or_default();
                        Err(ErrorData::invalid_params(format!("no tool is named {name}"), Some(json!({ "name": name }))))
                    }
                },
                Method::ListResources => Ok(json!({ "resources": [{ "uri": "memo://a", "name": "a" }] })),
                Method::ReadResource => match params["uri"].as_str() {
                    Some("memo://a") => Ok(json!({ "contents": [{ "uri": "memo://a", "mimeType": "text/plain", "text": "héllo" }, { "uri": "memo://a", "blob": "AAH/" }] })),
                    uri => Err(ErrorData::resource_not_found(format!("no resource is at {}", uri.unwrap_or_default()), None)),
                },
            }
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime")
    }

    /// A bridge served to this end: what is written here is what a
    /// script writes, and what is read here is what it reads.
    fn served() -> (DuplexStream, BufReader<DuplexStream>, tokio::task::JoinHandle<()>) {
        let (asks, asked) = tokio::io::duplex(1024);
        let (answered, answers) = tokio::io::duplex(1024);
        (asks, BufReader::new(answers), tokio::spawn(serve(Arc::new(Fake), asked, answered)))
    }

    /// The next answer, as JSON.
    async fn next(answers: &mut BufReader<DuplexStream>) -> Value {
        serde_json::from_slice(&line(answers).await.expect("an answer is read").expect("an answer is there")).expect("an answer is JSON")
    }

    #[test]
    fn a_request_is_answered_with_its_id() {
        runtime().block_on(async {
            let (mut asks, mut answers, _served) = served();
            asks.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/list\"}\n").await.expect("written");
            let answer = next(&mut answers).await;
            assert_eq!((&answer["jsonrpc"], &answer["id"], &answer["result"]["nextCursor"]), (&json!("2.0"), &json!(7), &json!("2")));
            assert_eq!(answer["result"]["tools"][0]["name"], "echo");
            // An `id` is whatever the script made it, and a refusal is the server's own.
            asks.write_all(b"{\"id\":\"a\",\"method\":\"tools/call\",\"params\":{\"name\":\"missing\"}}\r\n").await.expect("written");
            assert_eq!(next(&mut answers).await, json!({ "jsonrpc": "2.0", "id": "a", "error": { "code": -32602, "message": "no tool is named missing", "data": { "name": "missing" } } }));
        });
    }

    #[test]
    fn what_is_no_request_is_said_and_the_bridge_goes_on() {
        runtime().block_on(async {
            let (mut asks, mut answers, _served) = served();
            // Not JSON; no method; a method that is none of the four; an
            // empty line and a request with no `id`, which are given nothing.
            asks.write_all(b"nonsense\n{\"id\":1}\n{\"id\":2,\"method\":\"prompts/list\"}\n\n  \n{\"method\":\"tools/list\"}\n{\"id\":3,\"method\":\"resources/list\"}\n").await.expect("written");
            let unread = next(&mut answers).await;
            assert_eq!((&unread["id"], &unread["error"]["code"]), (&Value::Null, &json!(-32700)));
            let unnamed = next(&mut answers).await;
            assert_eq!((&unnamed["id"], &unnamed["error"]["code"]), (&Value::Null, &json!(-32600)));
            let unknown = next(&mut answers).await;
            assert_eq!((&unknown["id"], &unknown["error"]["code"]), (&json!(2), &json!(-32601)));
            let listed = next(&mut answers).await;
            assert_eq!((&listed["id"], &listed["result"]["resources"][0]["uri"]), (&json!(3), &json!("memo://a")));
        });
    }

    #[test]
    fn requests_are_answered_as_they_are_done() {
        runtime().block_on(async {
            let (mut asks, mut answers, _served) = served();
            asks.write_all(b"{\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\",\"arguments\":{\"wait\":300}}}\n{\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\"}}\n").await.expect("written");
            assert_eq!(next(&mut answers).await["id"], 2);
            assert_eq!(next(&mut answers).await["id"], 1);
        });
    }

    #[test]
    fn the_bridge_ends_with_the_script_or_with_a_line_too_long() {
        runtime().block_on(async {
            // The script's end closes, with a call in flight and a line
            // never ended: the bridge ends, and says nothing more.
            let (mut asks, mut answers, served) = served();
            asks.write_all(b"{\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\",\"arguments\":{\"wait\":60000}}}\n{\"id\":2").await.expect("written");
            drop(asks);
            served.await.expect("the bridge ended");
            let mut rest = Vec::new();
            answers.read_to_end(&mut rest).await.expect("read");
            assert!(rest.is_empty(), "{}", String::from_utf8_lossy(&rest));
        });
        runtime().block_on(async {
            let (asks, asked) = tokio::io::duplex(64 * 1024);
            let (answered, answers) = tokio::io::duplex(1024);
            let served = tokio::spawn(serve(Arc::new(Fake), asked, answered));
            let wrote = tokio::spawn(async move {
                let mut asks = asks;
                let piece = vec![b'x'; 1024 * 1024];
                // The bridge stops reading part way, which is the write's failure.
                for _ in 0..=LONGEST / piece.len() {
                    if asks.write_all(&piece).await.is_err() {
                        break;
                    }
                }
            });
            let mut answers = BufReader::new(answers);
            let last = next(&mut answers).await;
            assert_eq!((&last["id"], &last["error"]["code"]), (&Value::Null, &json!(-32600)));
            served.await.expect("the bridge ended");
            wrote.await.expect("the writer ended");
        });
    }

    /// The library itself, run by a Python against the fake: the script
    /// is `python/tests/library.py`, and what it asserts is what the
    /// library is held to. Run with `SORCERER_TEST_PYTHON` set to a
    /// Python, and skipped without.
    #[test]
    fn the_library_reaches_the_agents_tools() {
        let Ok(python) = std::env::var("SORCERER_TEST_PYTHON") else { return };
        // The bridge is the script's own first two descriptors, moved
        // aside before the script runs, so that what it prints is not
        // read as a request.
        const BEGUN: &str = "import os, runpy, sys\n\
            os.environ['SORCERER_BRIDGE'] = '%d,%d' % (os.dup(0), os.dup(1))\n\
            os.dup2(os.open(os.devnull, os.O_RDONLY), 0)\n\
            os.dup2(2, 1)\n\
            sys.path.insert(0, sys.argv[1])\n\
            runpy.run_path(sys.argv[2], run_name='__main__')\n";
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/python");
        runtime().block_on(async {
            let mut script = tokio::process::Command::new(python)
                .args(["-c", BEGUN, source, &format!("{source}/tests/library.py")])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("the Python runs");
            let (asks, answers) = (script.stdout.take().expect("its output"), script.stdin.take().expect("its input"));
            serve(Arc::new(Fake), asks, answers).await;
            let ended = script.wait_with_output().await.expect("the script ended");
            let said = String::from_utf8_lossy(&ended.stderr);
            assert!(ended.status.success(), "{said}");
            // A Python may say something of its own as it starts.
            assert!(said.trim_end().ends_with("the script's own output is not the bridge's"), "{said}");
        });
    }
}
