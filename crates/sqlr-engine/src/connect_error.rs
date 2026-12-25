//! What a failed connect says: the operating system's words, such as "Connection refused (os
//! error 61)", become a sentence that names the server and what to look at.

use sqlr_core::{ConnectionConfig, DriverError, ErrorKind};

/// `error` in plain words when it is the network's. A connection through an SSH tunnel keeps
/// its message: the address it dialled is not the one the user knows.
pub(crate) fn explain(cfg: &ConnectionConfig, mut error: DriverError) -> DriverError {
    let value = |key: &str| cfg.values.get(key).map(|v| v.trim()).unwrap_or_default();
    let host = value("host");
    if host.is_empty()
        || value("ssh_enabled") == "true"
        || matches!(error.kind, ErrorKind::Auth | ErrorKind::Cancelled)
    {
        return error;
    }
    let address = match value("port") {
        "" => host.to_string(),
        port => format!("{host}:{port}"),
    };
    let lower = error.message.to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    let plain = if says(&["connection refused", "actively refused"]) {
        format!(
            "Nothing is listening at {address} (connection refused). Check the port and that the server is running."
        )
    } else if says(&[
        "failed to lookup address",
        "nodename nor servname",
        "name or service not known",
        "no such host",
        "dns error",
    ]) {
        format!(
            "The host \"{host}\" was not found. Check its name, or the network or VPN it is on."
        )
    } else if says(&["no route to host", "network is unreachable", "host is down"]) {
        format!("{address} cannot be reached from this computer. Check the network or the VPN.")
    } else if says(&["timed out", "deadline has elapsed"]) {
        error.kind = ErrorKind::Timeout;
        format!("{address} did not answer in time. Check the host, the firewall or the VPN.")
    } else if says(&[
        "too many clients",
        "too many connections",
        "remaining connection slots",
    ]) {
        format!(
            "{address} takes no more connections ({}). Close some, or try again in a moment.",
            error.message.trim_end_matches('.')
        )
    } else {
        return error;
    };
    error.message = plain;
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(values: &[(&str, &str)]) -> ConnectionConfig {
        ConnectionConfig {
            id: "c".into(),
            name: "c".into(),
            driver: "postgres".into(),
            values: values
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            group: None,
            color: None,
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        }
    }

    fn said(cfg: &ConnectionConfig, message: &str) -> String {
        explain(cfg, DriverError::new(ErrorKind::Connection, message)).message
    }

    #[test]
    fn a_full_server_says_what_to_do() {
        assert_eq!(
            said(
                &cfg(&[("host", "db.local"), ("port", "5432")]),
                "sorry, too many clients already"
            ),
            "db.local:5432 takes no more connections (sorry, too many clients already). \
             Close some, or try again in a moment."
        );
    }

    #[test]
    fn a_network_failure_names_the_server_in_plain_words() {
        let server = cfg(&[("host", "db.local"), ("port", "5432")]);
        for (raw, start) in [
            (
                "error connecting to server: Connection refused (os error 61)",
                "Nothing is listening at db.local:5432",
            ),
            (
                "failed to lookup address information: nodename nor servname provided",
                "The host \"db.local\" was not found",
            ),
            (
                "No route to host (os error 65)",
                "db.local:5432 cannot be reached",
            ),
            (
                "connection timed out",
                "db.local:5432 did not answer in time",
            ),
        ] {
            let message = said(&server, raw);
            assert!(message.starts_with(start), "{message}");
            assert!(!message.contains("os error"), "{message}");
        }
    }

    #[test]
    fn other_failures_keep_their_words() {
        let server = cfg(&[("host", "db.local")]);
        assert_eq!(
            said(&server, "database \"x\" does not exist"),
            "database \"x\" does not exist"
        );
        let tunnel = cfg(&[("host", "db.local"), ("ssh_enabled", "true")]);
        assert_eq!(said(&tunnel, "Connection refused"), "Connection refused");
        let file = cfg(&[("path", "/x.db")]);
        assert_eq!(said(&file, "timed out"), "timed out");
    }
}
