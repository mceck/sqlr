//! What a failed connect says: the operating system's words, such as "Connection refused (os
//! error 61)", become a sentence that names the server and what to look at.

use sqlr_core::{ConnectionConfig, DriverError, ErrorKind};

/// `error` in plain words when it is the network's. A connection through an SSH tunnel keeps
/// its message: the address it dialled is not the one the user knows.
pub(crate) fn explain(cfg: &ConnectionConfig, mut error: DriverError) -> DriverError {
    if let Some(plain) = certificate(&error.message) {
        error.message = plain;
        return error;
    }
    for os in ["I/O error: ", ""] {
        let raw = format!("{os}No such file or directory (os error 2)");
        error.message = error.message.replace(&raw, "the file does not exist");
    }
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

/// What a certificate the TLS library refused means, and what to do about it.
fn certificate(message: &str) -> Option<String> {
    let (_, reason) = message.split_once("invalid peer certificate: ")?;
    if reason.starts_with("UnknownIssuer") {
        return Some(
            "The server's certificate is signed by an authority this computer does not know. \
             Choose the certificate of that authority in the TLS settings of the connection."
                .into(),
        );
    }
    if reason.to_lowercase().contains("expired") {
        return Some(
            "The server's certificate has expired. It must be renewed on the server.".into(),
        );
    }
    // `… valid for name "localhost"; certificate is only valid for DnsName("db.local")`
    let quoted: Vec<&str> = reason.split('"').skip(1).step_by(2).collect();
    match quoted.as_slice() {
        [used, names @ ..] if !names.is_empty() && reason.contains("not valid for name") => {
            Some(format!(
                "The server's certificate is for {}, not for {used}. Use that name as the host, \
                 or a TLS mode that does not check it.",
                names.join(", ")
            ))
        }
        _ => None,
    }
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
    fn a_refused_certificate_says_what_to_do() {
        let server = cfg(&[("host", "localhost"), ("ssh_enabled", "true")]);
        let raw = "error performing TLS handshake: invalid peer certificate: ";
        let unknown = said(&server, &format!("{raw}UnknownIssuer"));
        assert!(
            unknown.contains("authority this computer does not know"),
            "{unknown}"
        );
        let name = format!(
            "{raw}certificate not valid for name \"localhost\"; certificate is only valid for \
             DnsName(\"db.local\")"
        );
        let name = said(&server, &name);
        assert!(
            name.contains("is for db.local, not for localhost"),
            "{name}"
        );
        let old = said(
            &server,
            &format!("{raw}certificate expired: verification time 1"),
        );
        assert!(old.contains("has expired"), "{old}");
    }

    #[test]
    fn a_missing_file_is_said_in_plain_words() {
        let raw = "cannot read TLS root certificate `/ca`: I/O error: No such file or directory (os error 2)";
        assert_eq!(
            said(&cfg(&[("host", "db")]), raw),
            "cannot read TLS root certificate `/ca`: the file does not exist"
        );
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
