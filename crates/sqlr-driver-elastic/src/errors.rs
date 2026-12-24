//! Mapping HTTP failures and Elasticsearch error bodies to the shared `DriverError`.

use serde_json::Value;
use sqlr_core::{DriverError, ErrorKind};

/// `e` and its sources, joined by `: `.
fn chain(e: &dyn std::error::Error) -> String {
    let mut message = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let text = s.to_string();
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = s.source();
    }
    message
}

/// A transport failure (connect, TLS, timeout).
#[expect(
    clippy::needless_pass_by_value,
    reason = "used as a `map_err` function pointer, which receives the error by value"
)]
pub(crate) fn http_error(e: reqwest::Error) -> DriverError {
    let kind = if e.is_timeout() {
        ErrorKind::Timeout
    } else {
        ErrorKind::Connection
    };
    DriverError::new(kind, chain(&e))
}

/// The `type` and `reason` of an error body, from `error` or its first root cause.
pub(crate) fn error_parts(body: &Value) -> (Option<String>, Option<String>) {
    let err = &body["error"];
    if let Some(s) = err.as_str() {
        return (None, Some(s.to_string()));
    }
    let pick = |v: &Value, k: &str| v[k].as_str().map(String::from);
    let root = &err["root_cause"][0];
    // "all shards failed" says nothing: the shard knows why.
    let (first, second) = if err["type"] == SHARDS_FAILED && root["type"].is_string() {
        (root, err)
    } else {
        (err, root)
    };
    let reason = pick(first, "reason").or_else(|| pick(second, "reason"));
    (
        pick(first, "type").or_else(|| pick(second, "type")),
        // "runtime error" of a script is a title too.
        match (reason, script_cause(err)) {
            (Some(reason), Some(cause)) if first["type"] == "script_exception" => {
                Some(format!("{reason}: {cause}"))
            }
            (reason, _) => reason,
        },
    )
}

const SHARDS_FAILED: &str = "search_phase_execution_exception";

/// The innermost cause under a script's error.
fn script_cause(err: &Value) -> Option<&str> {
    let shard = &err["failed_shards"][0]["reason"];
    let mut cause = &(if shard.is_object() { shard } else { err })["caused_by"];
    while cause["caused_by"].is_object() {
        cause = &cause["caused_by"];
    }
    cause["reason"].as_str()
}

/// Whether a request failed because its task was cancelled.
fn is_cancelled(err: &Value) -> bool {
    [
        err,
        &err["root_cause"][0],
        &err["failed_shards"][0]["reason"],
        &err["caused_by"],
    ]
    .iter()
    .any(|e| e["type"] == "task_cancelled_exception")
}

/// The first failure of a `_…_by_query` response, with how many documents it left out.
pub(crate) fn by_query_failure(resp: &Value) -> Option<DriverError> {
    let failures = resp["failures"].as_array()?;
    let first = failures.first()?;
    let text = |k: &str| {
        first["cause"][k]
            .as_str()
            .or_else(|| first["error"][k].as_str())
    };
    Some(DriverError::new(
        ErrorKind::Other,
        format!(
            "{} of {} documents failed; the first: {}: {}",
            failures.len(),
            resp["total"].as_u64().unwrap_or(0),
            text("type").unwrap_or("unknown"),
            text("reason").unwrap_or("no reason given")
        ),
    ))
}

/// The error for a non-2xx response.
pub(crate) fn status_error(status: u16, body: &Value, text: &str) -> DriverError {
    // A `_…_by_query` that met conflicts answers 409 with its counts, not with an error.
    if let Some(e) = by_query_failure(body) {
        return e;
    }
    if is_cancelled(&body["error"]) {
        return DriverError::new(ErrorKind::Cancelled, "cancelled");
    }
    let (ty, reason) = error_parts(body);
    let reason = reason.unwrap_or_else(|| {
        let t = text.trim();
        if t.is_empty() {
            format!("HTTP {status}")
        } else {
            t.chars().take(500).collect()
        }
    });
    let kind = match status {
        401 => ErrorKind::Auth,
        403 => ErrorKind::Permission,
        400 => ErrorKind::Syntax,
        408 | 504 => ErrorKind::Timeout,
        502 | 503 => ErrorKind::Connection,
        _ => ErrorKind::Other,
    };
    let message = match (kind, ty) {
        (ErrorKind::Auth, _) => format!("Authentication failed: {reason}"),
        (_, Some(ty)) => format!("{ty}: {reason}"),
        (_, None) => reason,
    };
    DriverError::new(kind, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_search_says_what_its_shard_says() {
        let failed = |root: Value, shard: Value| {
            let body = serde_json::json!({"error": {
                "type": "search_phase_execution_exception", "reason": "all shards failed",
                "root_cause": [root], "failed_shards": [{"shard": 0, "reason": shard}]
            }, "status": 400});
            status_error(400, &body, "")
        };
        let cause = serde_json::json!({
            "type": "illegal_argument_exception", "reason": "Fielddata is disabled on [descr]"
        });
        assert_eq!(
            failed(cause.clone(), cause).message,
            "illegal_argument_exception: Fielddata is disabled on [descr]"
        );
        let e = failed(
            serde_json::json!({"type": "script_exception", "reason": "runtime error"}),
            serde_json::json!({"type": "script_exception", "reason": "runtime error",
                "caused_by": {"type": "x", "reason": "outer",
                    "caused_by": {"type": "y", "reason": "No field found for [nope]"}}}),
        );
        assert_eq!(
            e.message,
            "script_exception: runtime error: No field found for [nope]"
        );
        let stopped = serde_json::json!({
            "type": "task_cancelled_exception", "reason": "task cancelled [by user request]"
        });
        assert_eq!(failed(stopped.clone(), stopped).kind, ErrorKind::Cancelled);
    }

    #[test]
    fn error_bodies() {
        let body = serde_json::json!({
            "error": {"root_cause": [{"type": "index_not_found_exception", "reason": "no such index [x]"}],
                      "type": "index_not_found_exception", "reason": "no such index [x]"},
            "status": 404
        });
        let e = status_error(404, &body, "");
        assert_eq!(e.kind, ErrorKind::Other);
        assert_eq!(e.message, "index_not_found_exception: no such index [x]");
        let e = status_error(
            401,
            &serde_json::json!({"error": {"type": "security_exception", "reason": "unable to authenticate user [elastic]"}}),
            "",
        );
        assert_eq!(e.kind, ErrorKind::Auth);
        assert!(e.message.starts_with("Authentication failed: unable"));
        // A delete by query that met a document changed meanwhile.
        let conflict = serde_json::json!({
            "total": 3, "deleted": 2, "version_conflicts": 1,
            "failures": [{"index": "x", "id": "1", "status": 409, "cause": {
                "type": "version_conflict_engine_exception", "reason": "[1]: version conflict"}}]
        });
        assert_eq!(
            status_error(409, &conflict, "{…}").message,
            "1 of 3 documents failed; the first: version_conflict_engine_exception: [1]: version conflict"
        );
        let e = status_error(400, &Value::Null, "bad");
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Syntax, "bad"));
    }
}
