//! Requests and responses of JSON-RPC 2.0.

use std::{error::Error, fmt};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{MAX_BATCH, MAX_REQUEST, Session};

/// An error that a request is answered with.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RpcError {
    /// One of the codes in this type's constants.
    pub code: i32,
    /// What went wrong.
    pub message: String,
    /// More about it, for programs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// The line isn't JSON.
    pub const PARSE: i32 = -32700;
    /// The JSON isn't a request, or is too large.
    pub const INVALID_REQUEST: i32 = -32600;
    /// There is no such method.
    pub const METHOD_NOT_FOUND: i32 = -32601;
    /// The method doesn't take these parameters.
    pub const INVALID_PARAMS: i32 = -32602;
    /// The method failed.
    pub const INTERNAL: i32 = -32603;
    /// The tree changed since the revision an action was meant for. `data` has the current one.
    pub const STALE_REVISION: i32 = -32001;
    /// The revision to compare with is too old, or never existed.
    pub const UNKNOWN_REVISION: i32 = -32002;
    /// The backend draws no pixels.
    pub const NO_PIXELS: i32 = -32003;
    /// The condition didn't come true in time.
    pub const TIMEOUT: i32 = -32004;
    /// There is no such window or node.
    pub const NOT_FOUND: i32 = -32005;
    /// The node doesn't support the action. `data` has those it does.
    pub const UNSUPPORTED_ACTION: i32 = -32006;

    pub(super) fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub(super) fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub(super) fn too_long() -> Self {
        Self::new(
            Self::INVALID_REQUEST,
            format!("a request is longer than {MAX_REQUEST} bytes"),
        )
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl Error for RpcError {}

impl From<anyhow::Error> for RpcError {
    fn from(error: anyhow::Error) -> Self {
        Self::new(Self::INTERNAL, format!("{error:#}"))
    }
}

/// Runs the request or batch on a line and returns the line to answer with, if any.
pub(super) fn answer(session: &mut Session, line: &[u8]) -> Option<Vec<u8>> {
    let response = match serde_json::from_slice(line) {
        Err(error) => Some(failure(
            Value::Null,
            RpcError::new(RpcError::PARSE, error.to_string()),
        )),
        Ok(Value::Array(requests)) if requests.is_empty() || requests.len() > MAX_BATCH => {
            Some(failure(
                Value::Null,
                RpcError::new(
                    RpcError::INVALID_REQUEST,
                    format!("a batch must have 1 to {MAX_BATCH} requests"),
                ),
            ))
        }
        Ok(Value::Array(requests)) => {
            let responses: Vec<Value> = requests
                .into_iter()
                .filter_map(|request| respond(session, request))
                .collect();
            (!responses.is_empty()).then_some(Value::Array(responses))
        }
        Ok(request) => respond(session, request),
    }?;
    Some(to_line(&response))
}

/// The line that reports an error that belongs to no request.
pub(super) fn error_line(error: RpcError) -> Vec<u8> {
    to_line(&failure(Value::Null, error))
}

fn to_line(response: &Value) -> Vec<u8> {
    let mut line = response.to_string().into_bytes();
    line.push(b'\n');
    line
}

fn respond(session: &mut Session, request: Value) -> Option<Value> {
    let request = match Request::parse(request) {
        Ok(request) => request,
        Err((id, message)) => {
            return Some(failure(
                id,
                RpcError::new(RpcError::INVALID_REQUEST, message),
            ));
        }
    };
    let result = session.call(&request.method, request.params);
    // A request without an id is a notification, which is never answered.
    let id = request.id?;
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => failure(id, error),
    })
}

fn failure(id: Value, error: RpcError) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

struct Request {
    id: Option<Value>,
    method: String,
    params: Option<Value>,
}

impl Request {
    /// Fails with the id to answer with, which is null if the request has no valid one.
    fn parse(request: Value) -> Result<Self, (Value, &'static str)> {
        let Value::Object(mut request) = request else {
            return Err((Value::Null, "a request must be an object"));
        };
        let id = request.remove("id");
        if !matches!(
            id,
            None | Some(Value::Null | Value::String(_) | Value::Number(_))
        ) {
            return Err((Value::Null, "the id must be a string, a number or null"));
        }
        let fail = |message| Err((id.clone().unwrap_or(Value::Null), message));
        if request.get("jsonrpc") != Some(&json!("2.0")) {
            return fail("jsonrpc must be \"2.0\"");
        }
        let Some(Value::String(method)) = request.remove("method") else {
            return fail("the method must be a string");
        };
        let params = request.remove("params");
        if !matches!(params, None | Some(Value::Object(_) | Value::Array(_))) {
            return fail("params must be an object or a list");
        }
        Ok(Self { id, method, params })
    }
}

/// Reads the parameters of a method, which are given by name.
pub(super) fn parse_params<T: serde::de::DeserializeOwned>(
    params: Option<Value>,
) -> Result<T, RpcError> {
    let params = params.unwrap_or_else(|| Value::Object(Map::new()));
    if !params.is_object() {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "parameters must be given by name",
        ));
    }
    serde_json::from_value(params)
        .map_err(|error| RpcError::new(RpcError::INVALID_PARAMS, error.to_string()))
}
