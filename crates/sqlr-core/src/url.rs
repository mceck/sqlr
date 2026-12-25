//! Connection URLs (`postgresql://user@host:5432/db?sslmode=require`, `sqlite:/path/to.db`).
//!
//! A URL fills the connection form; it is never stored. [`parse_connection_url`] refuses a
//! password; [`split_url_secrets`] takes it out first, for the form's masked field.

use std::collections::BTreeMap;

use crate::config::Secrets;
use crate::manifest::{DriverManifest, FieldType};

/// Why a connection URL is refused. No message echoes text that may hold a password.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UrlError {
    /// A `%` that is not followed by two hex digits.
    #[error("Invalid percent-encoding in the URL")]
    InvalidPercentEncoding,
    /// Percent-decoded text that is not UTF-8.
    #[error("Invalid UTF-8 in the URL")]
    InvalidUtf8,
    /// The URL holds a password.
    #[error("Remove the password from the URL; enter it in the Password field")]
    PasswordRefused,
    /// The text has no scheme.
    #[error("Not a connection URL: \"{url}\"")]
    NotAUrl {
        /// The text, with any password redacted.
        url: String,
    },
    /// A file URL with an authority other than `localhost`.
    #[error(
        "A {scheme} URL names a local file by its full path: \
         {scheme}:///path/to/file.db"
    )]
    FileUrlAuthority {
        /// The URL scheme.
        scheme: String,
    },
    /// A network URL without `//` after the scheme.
    #[error("Expected \"{scheme}://\" in the URL")]
    MissingSlashes {
        /// The URL scheme.
        scheme: String,
    },
    /// A `[` host without its `]`.
    #[error("Unclosed \"[\" in the host")]
    UnclosedBracket,
    /// Something other than `:port` after a bracketed host.
    #[error("Expected \":port\" after the host")]
    ExpectedPort,
    /// An unbracketed IPv6 address.
    #[error("Put an IPv6 address in brackets, as in [::1]:5432")]
    Ipv6NeedsBrackets,
    /// More than one host, as a cluster's URL has.
    #[error("Keep one host in the URL: sqlr connects to one server")]
    SeveralHosts,
    /// A port that is not a number from 1 to 65535.
    #[error("Invalid port: it must be a number from 1 to 65535")]
    InvalidPort,
}

/// The parts of a connection URL. `path` is set for file databases (`sqlite:`), the
/// network parts otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionUrl {
    /// Lowercase.
    pub scheme: String,
    /// User name, without a password.
    pub user: Option<String>,
    /// Host name.
    pub host: Option<String>,
    /// Port number.
    pub port: Option<u16>,
    /// Database name.
    pub database: Option<String>,
    /// File path of a file database.
    pub path: Option<String>,
    /// Query parameters in order, percent-decoded.
    pub params: Vec<(String, String)>,
}

/// Schemes whose URL names a file instead of a server.
const FILE_SCHEMES: &[&str] = &["sqlite", "sqlite3", "duckdb", "h2", "file"];

fn percent_decode(text: &str) -> Result<String, UrlError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text
                .get(i + 1..i + 3)
                .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or(UrlError::InvalidPercentEncoding)?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| UrlError::InvalidUtf8)
}

fn is_password_key(key: &str) -> bool {
    let key = normalized(key);
    key == "pass"
        || key == "apikey"
        || ["password", "passwd", "pwd", "secret", "token"]
            .iter()
            .any(|word| key.contains(word))
}

/// Whether an authority without `@` may hold a half-typed `user:password`: something after
/// the last `:` that is not a port number.
fn may_hide_password(authority: &str) -> bool {
    if authority.contains('@') {
        return false;
    }
    let host_port = match authority.strip_prefix('[') {
        Some(v6) => v6.split_once(']').map_or("", |(_, tail)| tail),
        None => authority,
    };
    host_port
        .rsplit_once(':')
        .is_some_and(|(_, port)| !port.is_empty() && !port.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_params(query: &str) -> Result<Vec<(String, String)>, UrlError> {
    let mut params = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k)?;
        if is_password_key(&key) {
            return Err(UrlError::PasswordRefused);
        }
        params.push((key, percent_decode(v)?));
    }
    Ok(params)
}

/// Parses `scheme://[user@]host[:port][/database][?k=v&…]` or `sqlite:[//]/path[?k=v]`.
/// A URL holding a password is refused.
pub fn parse_connection_url(url: &str) -> Result<ConnectionUrl, UrlError> {
    let url = url.trim();
    let (scheme, rest) = url
        .split_once(':')
        .filter(|(s, _)| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        })
        .ok_or_else(|| UrlError::NotAUrl {
            url: redact_url(url),
        })?;
    let scheme = scheme.to_ascii_lowercase();
    // The fragment ends the query too.
    let rest = rest.split('#').next().unwrap_or_default();
    let (rest, query) = match rest.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (rest, None),
    };
    let params = parse_params(query.unwrap_or_default())?;

    if FILE_SCHEMES.contains(&scheme.as_str()) {
        // `sqlite:/abs`, `sqlite:///abs` and `sqlite://localhost/abs` all name `/abs`. Any
        // other authority (`sqlite://foo.db`, `sqlite://host/abs`) is refused: it would name
        // a file on another host, or a relative path that depends on the working directory.
        let path = match rest.strip_prefix("//") {
            Some(after) => {
                let slash = after.find('/').unwrap_or(after.len());
                let authority = &after[..slash];
                if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
                    return Err(UrlError::FileUrlAuthority { scheme });
                }
                &after[slash..]
            }
            None => rest,
        };
        let path = percent_decode(path)?;
        return Ok(ConnectionUrl {
            scheme,
            user: None,
            host: None,
            port: None,
            database: None,
            path: (!path.is_empty()).then_some(path),
            params,
        });
    }

    let after = rest
        .strip_prefix("//")
        .ok_or_else(|| UrlError::MissingSlashes {
            scheme: scheme.clone(),
        })?;
    let (authority, database) = match after.find('/') {
        Some(slash) => (&after[..slash], Some(&after[slash + 1..])),
        None => (after, None),
    };
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(at) => (Some(&authority[..at]), &authority[at + 1..]),
        None => (None, authority),
    };
    let user = match userinfo {
        Some(info) => {
            if let Some((user, password)) = info.split_once(':') {
                if !password.is_empty() {
                    return Err(UrlError::PasswordRefused);
                }
                Some(percent_decode(user)?)
            } else {
                Some(percent_decode(info)?)
            }
        }
        None => None,
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (host, tail) = v6.split_once(']').ok_or(UrlError::UnclosedBracket)?;
        let port = match tail {
            "" => None,
            t => Some(t.strip_prefix(':').ok_or(UrlError::ExpectedPort)?),
        };
        (host.to_string(), port)
    } else if hostport.contains(',') {
        return Err(UrlError::SeveralHosts);
    } else if hostport.matches(':').count() > 1 {
        // `::1` is not host `:` and port `1`. The text is not echoed: it may hold a password.
        return Err(UrlError::Ipv6NeedsBrackets);
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (percent_decode(h)?, Some(p)),
            None => (percent_decode(hostport)?, None),
        }
    };
    // The port text is never echoed: before the `@` is typed it may be a password.
    let port = match port {
        None | Some("") => None,
        Some(p) => Some(
            p.parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or(UrlError::InvalidPort)?,
        ),
    };
    let database = match database {
        Some(d) if !d.is_empty() => Some(percent_decode(d)?),
        _ => None,
    };
    Ok(ConnectionUrl {
        scheme,
        user: user.filter(|u| !u.is_empty()),
        host: (!host.is_empty()).then_some(host),
        port,
        database,
        path: None,
        params,
    })
}

/// A JDBC URL, as Java tools show it, in the form the drivers here take: `jdbc:` goes, the
/// `;key=value` properties of SQL Server become parameters, and an Oracle service or SID its
/// path. A password stays a password (`user:password@`), for [`split_url_secrets`] to take.
/// `None` for anything else, and for a JDBC URL with no such form.
pub fn from_jdbc_url(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("jdbc:"))
        .map(|_| &url[5..])?;
    let userinfo = |user: &str, password: &str| match (user, password) {
        ("", "") => String::new(),
        (user, "") => format!("{}@", percent_encode(user)),
        (user, password) => format!("{}:{}@", percent_encode(user), percent_encode(password)),
    };
    if let Some(rest) = rest.strip_prefix("sqlserver://") {
        let (server, properties) = rest.split_once(';').unwrap_or((rest, ""));
        let (mut user, mut password, mut database) = ("", "", "");
        let mut params = Vec::new();
        for property in jdbc_properties(properties) {
            let Some((key, value)) = property.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let value = value
                .strip_prefix('{')
                .and_then(|v| v.strip_suffix('}'))
                .unwrap_or(value);
            match key.trim().to_ascii_lowercase().as_str() {
                "user" | "username" => user = value,
                "password" => password = value,
                "database" | "databasename" => database = value,
                // Without encryption the driver still encrypts the login.
                "encrypt" => params.push(match value.to_ascii_lowercase().as_str() {
                    "false" | "optional" => "encryption=off".to_string(),
                    _ => "encryption=required".to_string(),
                }),
                "trustservercertificate" => {
                    params.push(format!(
                        "trust_server_certificate={}",
                        percent_encode(value)
                    ));
                }
                "applicationname" => {
                    params.push(format!("application_name={}", percent_encode(value)));
                }
                _ => {}
            }
        }
        let query = if params.is_empty() {
            String::new()
        } else {
            format!("?{}", params.join("&"))
        };
        return Some(format!(
            "sqlserver://{}{}/{}{query}",
            userinfo(user, password),
            server.trim_end_matches('/'),
            percent_encode(database),
        ));
    }
    if let Some(rest) = rest.strip_prefix("oracle:thin:") {
        let (login, address) = rest.rsplit_once('@')?;
        let (user, password) = login.split_once('/').unwrap_or((login, ""));
        let address = address.split('?').next().unwrap_or_default();
        let (tls, address) = match address.split_once("://") {
            Some((protocol, address)) => (protocol.eq_ignore_ascii_case("tcps"), address),
            None => (false, address.strip_prefix("//").unwrap_or(address)),
        };
        // A whole connect descriptor.
        if address.starts_with('(') {
            return None;
        }
        // `host:port/service`, or `host:port:SID`.
        let (server, service, sid) = match address.split_once('/') {
            Some((server, service)) => (server, service, false),
            None if address.matches(':').count() == 2 => {
                let (server, sid) = address.rsplit_once(':')?;
                (server, sid, true)
            }
            None => (address, "", false),
        };
        return Some(format!(
            "oracle://{}{server}/{}{}",
            userinfo(user, password),
            percent_encode(service),
            match (sid, tls) {
                (true, true) => "?service_type=sid&tls=true",
                (true, false) => "?service_type=sid",
                (false, true) => "?tls=true",
                (false, false) => "",
            },
        ));
    }
    if let Some(rest) = rest.strip_prefix("sap://") {
        let (server, properties) = rest.split_once('?').unwrap_or((rest, ""));
        let (mut user, mut password, mut database) = Default::default();
        let mut params = Vec::new();
        for property in properties.split('&') {
            let (key, value) = property.split_once('=').unwrap_or_default();
            let value = percent_decode(value).ok()?;
            match key.to_ascii_lowercase().as_str() {
                "user" => user = value,
                "password" => password = value,
                "databasename" => database = value,
                "currentschema" => params.push(format!("schema={}", percent_encode(&value))),
                "encrypt" => params.push(format!("tls={}", value.eq_ignore_ascii_case("true"))),
                "validatecertificate" if value.eq_ignore_ascii_case("false") => {
                    params.push("tls_skip_verify=true".to_string());
                }
                _ => {}
            }
        }
        let query = if params.is_empty() {
            String::new()
        } else {
            format!("?{}", params.join("&"))
        };
        return Some(format!(
            "hana://{}{}/{}{query}",
            userinfo(&user, &password),
            server.trim_end_matches('/'),
            percent_encode(&database),
        ));
    }
    // H2 has everything in one: `mem:x`, a file, `tcp://…`, with settings behind `;`.
    if let Some(path) = rest.strip_prefix("h2:") {
        return Some(format!("h2:{}", encode_h2(path)));
    }
    if let Some(rest) = rest.strip_prefix("db2://") {
        let (server, tail) = rest.split_once('/').unwrap_or((rest, ""));
        let (database, properties) = tail.split_once(':').unwrap_or((tail, ""));
        let property = |name: &str| {
            properties
                .split(';')
                .filter_map(|p| p.split_once('='))
                .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
                .map_or("", |(_, value)| value)
        };
        return Some(format!(
            "db2://{}{server}/{}",
            userinfo(property("user"), property("password")),
            percent_encode(database),
        ));
    }
    // `jdbc:postgresql://…` is a URL of its own.
    let (scheme, tail) = rest.split_once(':')?;
    (!scheme.is_empty() && tail.starts_with("//")).then(|| rest.to_string())
}

/// The characters of an H2 path that would end or split a URL.
fn encode_h2(path: &str) -> String {
    path.replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
}

/// What [`take_jdbc_login`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JdbcLogin {
    /// The URL without it.
    pub url: String,
    /// The user of a `user:password@`, which goes with its password.
    pub user: Option<String>,
    /// The password.
    pub password: Option<String>,
}

/// Takes the password out of a JDBC URL of any database: a `password` property behind `?`,
/// `&`, `;` or `:`, or `user:password@`. `None` when it holds none.
pub fn take_jdbc_login(url: &str) -> Option<JdbcLogin> {
    for (at, _) in url.match_indices(['?', '&', ';', ':']) {
        let property = &url[at + 1..];
        let Some((key, rest)) = property.split_once('=') else {
            break;
        };
        if !["password", "passwd", "pwd"].contains(&key.trim().to_ascii_lowercase().as_str()) {
            continue;
        }
        let end = rest.find(['&', ';']).unwrap_or(rest.len());
        let encoded = url[at..].starts_with(['?', '&']);
        let value = &rest[..end];
        let password = encoded
            .then(|| percent_decode(value).ok())
            .flatten()
            .unwrap_or_else(|| value.to_string());
        // The separator before the property goes with it, unless another property follows.
        let after = &rest[end..];
        let url = match after.get(1..).filter(|more| !more.is_empty()) {
            Some(more) => format!("{}{more}", &url[..=at]),
            None if after.is_empty() => url[..at].to_string(),
            None => url[..=at].to_string(),
        };
        return Some(JdbcLogin {
            url,
            user: None,
            password: Some(password),
        });
    }
    let start = url.find("://")? + 3;
    let end = url[start..]
        .find(['/', '?', ';'])
        .map_or(url.len(), |i| start + i);
    let at = start + url[start..end].rfind('@')?;
    let (user, password) = url[start..at].split_once(':')?;
    Some(JdbcLogin {
        url: format!("{}{}", &url[..start], &url[at + 1..]),
        user: percent_decode(user).ok(),
        password: percent_decode(password).ok(),
    })
}

/// The `key=value` parts of a SQL Server JDBC URL; a value in braces may hold a `;`.
fn jdbc_properties(text: &str) -> Vec<&str> {
    let mut depth = 0usize;
    text.split(|c| {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        c == ';' && depth == 0
    })
    .collect()
}

/// `url` with any password replaced by `***`: `user:secret@`, password-like parameters
/// (keys compared percent-decoded), and the whole authority when it may hold a half-typed
/// `user:password` (no `@` yet, and text after its last `:` that is not a port).
///
/// An `@` past the end of the authority means the URL is invalid or its password holds a
/// `/`, `?` or `#`: everything from the first `:` up to the last `@` is redacted then, even
/// if that hides more than a password.
pub fn redact_url(url: &str) -> String {
    let mut out = url.to_string();
    // A malformed URL may lack `://` (a space instead of a colon, say) and still hold a
    // password in an authority-like `user:password@` part.
    let start = out.find("://").map_or(0, |i| i + 3);
    let end = out[start..]
        .find(['/', '?', '#'])
        .map_or(out.len(), |i| start + i);
    let last_at = out[start..].rfind('@').map(|i| start + i);
    if let Some(at) = last_at.filter(|&at| at > end) {
        if let Some(colon) = out[start..at].find(':') {
            out.replace_range(start + colon + 1..at, "***");
        }
    } else if may_hide_password(&out[start..end]) {
        out.replace_range(start..end, "***");
    } else if let Some(at) = out[start..end].rfind('@') {
        let at = start + at;
        if let Some(colon) = out[start..at].find(':') {
            out.replace_range(start + colon + 1..at, "***");
        }
    }
    if let Some(q) = out.find('?') {
        let query: Vec<String> = out[q + 1..]
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((k, _))
                    if is_password_key(k)
                        || percent_decode(k).is_ok_and(|k| is_password_key(&k)) =>
                {
                    format!("{k}=***")
                }
                _ => pair.to_string(),
            })
            .collect();
        out.truncate(q + 1);
        out.push_str(&query.join("&"));
    }
    out
}

/// The secret field a password-like parameter fills: the field of that name, or `password`
/// for its usual aliases.
fn secret_field<'a>(manifest: &'a DriverManifest, key: &str) -> Option<&'a str> {
    let key = normalized(key);
    let key = match key.as_str() {
        "pass" | "passwd" | "pwd" => "password",
        other => other,
    };
    manifest
        .fields
        .iter()
        .find(|f| f.secret && normalized(&f.key) == key)
        .map(|f| f.key.as_str())
}

/// Takes the password out of `url` (`user:password@`, or a password-like parameter) when
/// `manifest` has a secret field for it: the URL without it, and the secrets by field key.
/// `None` when there is nothing to take, or it cannot be told apart from the rest.
pub fn split_url_secrets(url: &str, manifest: &DriverManifest) -> Option<(String, Secrets)> {
    let mut out = url.trim().to_string();
    let mut secrets = BTreeMap::new();
    if out.starts_with("h2:") {
        let login = take_jdbc_login(&out)?;
        secrets.insert(
            secret_field(manifest, "password")?.to_string(),
            login.password?,
        );
        return Some((login.url, Secrets(secrets)));
    }
    let start = out.find("://")? + 3;
    if let Some(q) = out.find('?') {
        let (query, fragment) = match out[q + 1..].split_once('#') {
            Some((query, fragment)) => (query, Some(fragment)),
            None => (&out[q + 1..], None),
        };
        let mut kept = Vec::new();
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let key = percent_decode(k).ok()?;
            match secret_field(manifest, &key).filter(|_| is_password_key(&key)) {
                Some(field) => {
                    secrets.insert(field.to_string(), percent_decode(v).ok()?);
                }
                None => kept.push(pair),
            }
        }
        if !secrets.is_empty() {
            let mut rest = kept.join("&");
            if !rest.is_empty() {
                rest.insert(0, '?');
            }
            if let Some(fragment) = fragment {
                rest.push('#');
                rest.push_str(fragment);
            }
            out.replace_range(q.., &rest);
        }
    }
    let end = out[start..]
        .find(['/', '?', '#'])
        .map_or(out.len(), |i| start + i);
    // A raw `/` or `?` in the password: where it ends cannot be told.
    if out[end..]
        .split('?')
        .next()
        .is_some_and(|p| p.contains('@'))
    {
        return None;
    }
    if let Some(at) = out[start..end].rfind('@').map(|i| start + i)
        && let Some(colon) = out[start..at].find(':').map(|i| start + i)
        && colon + 1 < at
        && let Some(field) = secret_field(manifest, "password")
    {
        secrets.insert(field.to_string(), percent_decode(&out[colon + 1..at]).ok()?);
        // Redis logs in with a password alone: nothing is left before the host.
        let user = if colon == start { at + 1 } else { at };
        out.replace_range(colon..user, "");
    }
    secrets.retain(|_, v| !v.is_empty());
    (!secrets.is_empty()).then_some((out, Secrets(secrets)))
}

/// Lowercase without `_` and `-`, so `sslmode`, `ssl_mode` and `ssl-mode` match.
fn normalized(key: &str) -> String {
    key.chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

impl ConnectionUrl {
    /// The fields the URL sets beside its address: by a parameter, or TLS by its scheme.
    pub fn option_fields(&self, manifest: &DriverManifest) -> Vec<String> {
        let mut names: Vec<String> = self.params.iter().map(|(k, _)| normalized(k)).collect();
        if names.iter().any(|n| n == "encrypt") {
            names.push("encryption".into());
        }
        if self.scheme == "rediss" {
            names.push("tls".into());
        }
        let address = ["host", "port", "database", "service", "user", "path"];
        manifest
            .fields
            .iter()
            .filter(|f| !f.secret && !address.contains(&f.key.as_str()))
            .filter(|f| names.contains(&normalized(&f.key)))
            .map(|f| f.key.clone())
            .collect()
    }

    /// Writes the URL's parts into the form `values` of `manifest`'s fields: `host`, `port`,
    /// `database`, `user`, `path`, and each parameter whose name matches a field key
    /// (ignoring case, `_` and `-`). A choice takes the option matching the value the same way.
    /// The scheme sets a `scheme` field, and `rediss` turns TLS on. Returns what went nowhere:
    /// a parameter without a field by its name, and with its value when only that is unknown.
    pub fn apply(
        &self,
        manifest: &DriverManifest,
        values: &mut BTreeMap<String, String>,
    ) -> Vec<String> {
        let known = |key: &str| {
            let mut fields = manifest.fields.iter();
            fields.find(|f| !f.secret && normalized(&f.key) == normalized(key))
        };
        let mut set = |key: &str, value: &str| {
            let Some(field) = known(key) else {
                return false;
            };
            let value = match &field.ty {
                FieldType::Choice(options) => {
                    match options
                        .iter()
                        .find(|(v, _)| normalized(v) == normalized(value))
                    {
                        Some((v, _)) => v.clone(),
                        None => return false,
                    }
                }
                _ => value.to_string(),
            };
            values.insert(field.key.clone(), value);
            true
        };
        // The scheme alone may ask for TLS: `rediss://`, or `https://` to Elasticsearch.
        if self.scheme == "rediss" {
            set("tls", "required");
        }
        set("scheme", &self.scheme);
        if let Some(host) = &self.host {
            set("host", host);
        }
        let mut unused = Vec::new();
        if let Some(port) = self.port {
            if !set("port", &port.to_string()) {
                unused.push(format!("port {port}"));
            }
        } else if self.scheme == "https" {
            set("port", "443");
        }
        if let Some(user) = &self.user
            && !set("user", user)
        {
            unused.push(format!("user {user}"));
        }
        if let Some(database) = &self.database {
            // Oracle's place after the host is its service.
            let service = set("service", database);
            if !set("database", database) && !service {
                unused.push(format!("/{database}"));
            }
        }
        if let Some(path) = &self.path {
            set("path", path);
        }
        for (key, value) in &self.params {
            let (field, value) = match normalized(key).as_str() {
                "dbname" => ("database", value.as_str()),
                "username" => ("user", value.as_str()),
                // SQL Server's own name for it, with yes or no.
                "encrypt" if known("encryption").is_some() => {
                    let off = ["false", "no", "optional"];
                    let off = off.iter().any(|o| value.eq_ignore_ascii_case(o));
                    ("encryption", if off { "off" } else { "required" })
                }
                _ => (key.as_str(), value.as_str()),
            };
            if !set(field, value) {
                unused.push(match known(field) {
                    Some(_) => format!("{key}={value}"),
                    None => key.clone(),
                });
            }
        }
        unused
    }
}

/// `text` with the characters that end a URL part percent-encoded.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '%' | '@' | ':' | '/' | '?' | '#' | '&' | '=' | ' ' | '[' | ']' => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// The fields a URL holds outside its parameters.
const URL_PARTS: &[&str] = &[
    "scheme", "user", "host", "port", "database", "service", "path", "url",
];

/// The URL of a saved connection, as the form's URL box reads it back:
/// `scheme://[user@]host[:port][/database][?field=value&…]`, or `sqlite:///path` for a file.
/// The parameters are the other fields that differ from their default, without those of the
/// SSH tunnel. It never holds a secret (configs keep none). `None` for a driver without URL
/// schemes.
pub fn connection_url(
    cfg: &crate::config::ConnectionConfig,
    manifest: &DriverManifest,
) -> Option<String> {
    let value = |key: &str| {
        cfg.value(manifest, key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let schemes = &manifest.url_schemes;
    let scheme = schemes
        .iter()
        .find(|s| Some(s.as_str()) == value("scheme"))
        .or(schemes.first())?;
    let params: Vec<String> = manifest
        .fields
        .iter()
        .filter(|f| !URL_PARTS.contains(&f.key.as_str()) && !f.key.starts_with("ssh_"))
        .filter(|f| !f.secret && !is_password_key(&f.key))
        .filter_map(|f| {
            let v = value(&f.key).filter(|v| Some(*v) != f.default.as_deref())?;
            Some(format!("{}={}", percent_encode(&f.key), percent_encode(v)))
        })
        .collect();
    let query = match params.len() {
        0 => String::new(),
        _ => format!("?{}", params.join("&")),
    };
    if FILE_SCHEMES.contains(&scheme.as_str()) {
        let path = value("path").unwrap_or_default();
        if path == ":memory:" {
            return Some(format!("{scheme}::memory:"));
        }
        if scheme == "h2" {
            return Some(format!("h2:{}", encode_h2(path)));
        }
        // A path is not an authority: encode the characters that would end or split the
        // URL, and keep a relative path relative (`//` would make it an authority).
        let path = path
            .split('/')
            .map(percent_encode)
            .collect::<Vec<_>>()
            .join("/");
        return Some(if path.starts_with('/') {
            format!("{scheme}://{path}{query}")
        } else {
            format!("{scheme}:{path}{query}")
        });
    }
    let mut url = format!("{scheme}://");
    if let Some(user) = value("user") {
        url.push_str(&percent_encode(user));
        url.push('@');
    }
    let host = value("host").unwrap_or("localhost");
    if host.contains(':') {
        url.push_str(&format!("[{host}]"));
    } else {
        url.push_str(&percent_encode(host));
    }
    if let Some(port) = value("port") {
        url.push(':');
        url.push_str(port);
    }
    if let Some(database) = value("database").or_else(|| value("service")) {
        url.push('/');
        url.push_str(&percent_encode(database));
    }
    url.push_str(&query);
    Some(redact_url(&url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{Capabilities, Family, FieldSpec, FieldType};

    fn secret_manifest(secrets: &[&str]) -> DriverManifest {
        let mut fields = vec![field("host", FieldType::Text)];
        fields.extend(secrets.iter().map(|key| FieldSpec {
            secret: true,
            ..field(key, FieldType::Password)
        }));
        DriverManifest {
            id: "pg".into(),
            name: "PG".into(),
            family: Family::Relational,
            capabilities: Capabilities::default(),
            fields,
            dialect: "pg".into(),
            url_schemes: vec!["pg".into()],
            default_port: Some(1),
            editing: None,
        }
    }

    #[test]
    fn a_password_is_split_from_the_url_that_holds_it() {
        let m = secret_manifest(&["password", "api_key"]);
        let split = |url: &str| split_url_secrets(url, &m).map(|(url, s)| (url, s.0));
        let password = |v: &str| BTreeMap::from([("password".to_string(), v.to_string())]);
        assert_eq!(
            split("pg://bob:p%40ss@h:1/db?ssl=on"),
            Some(("pg://bob@h:1/db?ssl=on".into(), password("p@ss")))
        );
        // An unescaped `@` in the password: the host starts after the last one.
        assert_eq!(
            split("pg://bob:p@ss@h/db"),
            Some(("pg://bob@h/db".into(), password("p@ss")))
        );
        assert_eq!(
            split("pg://h/db?a=1&pwd=x&b=2#f"),
            Some(("pg://h/db?a=1&b=2#f".into(), password("x")))
        );
        assert_eq!(
            split("pg://h/db?password=x"),
            Some(("pg://h/db".into(), password("x")))
        );
        assert_eq!(
            split("pg://h?apikey=k"),
            Some((
                "pg://h".into(),
                BTreeMap::from([("api_key".to_string(), "k".to_string())])
            ))
        );
        for nothing in [
            "pg://bob@h/db",
            "pg://bob:@h/db",
            "pg://h:12/db",
            "pg://h?token=t",
            "pg://bob:p@a/ss@h/db",
            "text",
        ] {
            assert_eq!(split(nothing), None, "{nothing}");
        }
        // No field to move it to: the caller refuses the URL.
        let none = secret_manifest(&[]);
        assert!(split_url_secrets("pg://bob:x@h", &none).is_none());
    }

    #[test]
    fn duckdb_urls_name_local_files_and_memory() {
        let file = parse_connection_url("duckdb:///tmp/my%20data.duckdb?read_only=true")
            .expect("DuckDB file URL");
        assert_eq!(file.path.as_deref(), Some("/tmp/my data.duckdb"));
        assert_eq!(file.host, None);
        assert_eq!(file.params, vec![("read_only".into(), "true".into())]);
        let memory = parse_connection_url("duckdb::memory:").expect("in-memory URL");
        assert_eq!(memory.path.as_deref(), Some(":memory:"));
        assert!(parse_connection_url("duckdb://remote/data.duckdb").is_err());
    }

    #[test]
    fn saved_duckdb_urls_round_trip_memory_and_reserved_path_characters() {
        let manifest = DriverManifest {
            id: "duckdb".into(),
            name: "DuckDB".into(),
            family: Family::Relational,
            capabilities: Capabilities::default(),
            fields: vec![field("path", FieldType::Text)],
            dialect: "duckdb".into(),
            url_schemes: vec!["duckdb".into()],
            default_port: None,
            editing: None,
        };
        let mut cfg = crate::config::ConnectionConfig {
            id: "c".into(),
            name: "DuckDB".into(),
            driver: "duckdb".into(),
            group: None,
            color: None,
            values: Default::default(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        };
        for path in [":memory:", "/tmp/data?#%.duckdb", "relative.duckdb"] {
            cfg.values.insert("path".into(), path.into());
            let url = connection_url(&cfg, &manifest).unwrap();
            assert_eq!(
                parse_connection_url(&url).unwrap().path.as_deref(),
                Some(path)
            );
        }
    }

    #[test]
    fn saved_sqlite_urls_round_trip_reserved_path_characters() {
        let manifest = DriverManifest {
            id: "sqlite".into(),
            name: "SQLite".into(),
            family: Family::Relational,
            capabilities: Capabilities::default(),
            fields: vec![field("path", FieldType::Text)],
            dialect: "sqlite".into(),
            url_schemes: vec!["sqlite".into()],
            default_port: None,
            editing: None,
        };
        let mut cfg = crate::config::ConnectionConfig {
            id: "c".into(),
            name: "SQLite".into(),
            driver: "sqlite".into(),
            group: None,
            color: None,
            values: Default::default(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        };
        for path in [":memory:", "/tmp/data?#%.db", "/tmp/a?b.db", "relative.db"] {
            cfg.values.insert("path".into(), path.into());
            let url = connection_url(&cfg, &manifest).unwrap();
            assert_eq!(
                parse_connection_url(&url).unwrap().path.as_deref(),
                Some(path),
                "{url}"
            );
        }
    }

    #[test]
    fn malformed_urls_without_a_scheme_separator_do_not_echo_passwords() {
        for url in ["postgresql //bob:secret@h", "postgresql bob:secret@h"] {
            let error = parse_connection_url(url).unwrap_err().to_string();
            assert!(!error.contains("secret"), "{error}");
            assert!(!redact_url(url).contains("secret"), "{}", redact_url(url));
        }
        assert_eq!(
            parse_connection_url("postgresql://h/db?x=%+1").unwrap_err(),
            UrlError::InvalidPercentEncoding
        );
        assert_eq!(
            parse_connection_url("postgresql://h/db?x=%-1").unwrap_err(),
            UrlError::InvalidPercentEncoding
        );
    }

    #[test]
    fn connection_url_reads_back() {
        let manifest = crate::manifest::DriverManifest {
            id: "pg".into(),
            name: "PG".into(),
            family: Family::Relational,
            capabilities: Capabilities::default(),
            fields: ["host", "port", "database", "user"]
                .iter()
                .map(|k| field(k, FieldType::Text))
                .collect(),
            dialect: "pg".into(),
            url_schemes: vec!["postgresql".into()],
            default_port: Some(5432),
            editing: None,
        };
        let cfg = crate::config::ConnectionConfig {
            id: "c".into(),
            name: "n".into(),
            driver: "pg".into(),
            group: None,
            color: None,
            values: [
                ("host".to_string(), "db.example".to_string()),
                ("port".to_string(), "6543".to_string()),
                ("user".to_string(), "bob@corp".to_string()),
                ("database".to_string(), "shop".to_string()),
            ]
            .into(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        };
        let url = connection_url(&cfg, &manifest).unwrap();
        assert_eq!(url, "postgresql://bob%40corp@db.example:6543/shop");
        let parsed = parse_connection_url(&url).unwrap();
        assert_eq!(parsed.user.as_deref(), Some("bob@corp"));
        assert_eq!(parsed.port, Some(6543));
    }

    #[test]
    fn a_rebuilt_url_keeps_what_differs_from_the_defaults() {
        let choice = |key: &str, options: &[&str]| FieldSpec {
            default: Some(options[0].into()),
            ..field(
                key,
                FieldType::Choice(
                    options
                        .iter()
                        .map(|o| (o.to_string(), o.to_string()))
                        .collect(),
                ),
            )
        };
        let mut manifest = secret_manifest(&["password"]);
        manifest.url_schemes = vec!["http".into(), "https".into()];
        manifest.fields.extend([
            choice("scheme", &["http", "https"]),
            choice("sslmode", &["prefer", "require"]),
            choice("role", &["any", "primary"]),
            field("options", FieldType::Text),
            field("ssh_host", FieldType::Text),
        ]);
        let url = "https://db/?sslmode=require&options=a%3Db%26c";
        let mut values = BTreeMap::new();
        let parsed = parse_connection_url(url).unwrap();
        parsed.apply(&manifest, &mut values);
        values.insert("ssh_host".into(), "jump".into());
        let cfg = crate::ConnectionConfig {
            id: "c".into(),
            name: "c".into(),
            driver: "pg".into(),
            group: None,
            color: None,
            values: values.clone(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        };
        let rebuilt = connection_url(&cfg, &manifest).unwrap();
        let mut again = BTreeMap::new();
        let parsed = parse_connection_url(&rebuilt).unwrap();
        parsed.apply(&manifest, &mut again);
        values.remove("ssh_host");
        values.insert("port".into(), "443".into());
        again.insert("port".into(), "443".into());
        assert_eq!(again, values, "{rebuilt}");
        assert!(rebuilt.starts_with("https://db"), "{rebuilt}");
        assert!(!rebuilt.contains("role"), "{rebuilt}");
    }

    #[test]
    fn an_h2_url_is_its_path() {
        for path in [
            "mem:x;MODE=MySQL",
            "tcp://db:9092/~/shop",
            "~/100%/a",
            "/data/shop",
        ] {
            let manifest = DriverManifest {
                url_schemes: vec!["h2".into()],
                default_port: None,
                fields: vec![field("path", FieldType::Text)],
                ..secret_manifest(&[])
            };
            let mut values = BTreeMap::new();
            let ours = from_jdbc_url(&format!("jdbc:h2:{path}")).unwrap();
            parse_connection_url(&ours)
                .unwrap()
                .apply(&manifest, &mut values);
            assert_eq!(values["path"], path, "{ours}");
            let cfg = crate::ConnectionConfig {
                id: "h".into(),
                name: "h".into(),
                driver: "jdbc-h2".into(),
                group: None,
                color: None,
                values,
                profile: None,
                save_secrets: true,
                agent_access: Default::default(),
            };
            assert_eq!(connection_url(&cfg, &manifest).unwrap(), ours);
        }
    }

    #[test]
    fn a_jdbc_url_gives_up_its_login() {
        let take = |url| take_jdbc_login(url).map(|l| (l.url, l.user, l.password));
        let some = |url: &str, user: Option<&str>, password: &str| {
            Some((url.into(), user.map(Into::into), Some(password.into())))
        };
        assert_eq!(
            take("jdbc:x://h/d?a=1&password=p%26w&b=2"),
            some("jdbc:x://h/d?a=1&b=2", None, "p&w")
        );
        assert_eq!(take("jdbc:x://h/d?pwd=s"), some("jdbc:x://h/d", None, "s"));
        assert_eq!(
            take("jdbc:db2://h:1/D:user=me;Password=a:b;"),
            some("jdbc:db2://h:1/D:user=me;", None, "a:b")
        );
        assert_eq!(
            take("jdbc:derby:x;create=true;password=s"),
            some("jdbc:derby:x;create=true", None, "s")
        );
        assert_eq!(
            take("jdbc:x://me:s3@h/d"),
            some("jdbc:x://h/d", Some("me"), "s3")
        );
        assert_eq!(take("jdbc:x://h/d?user=me"), None);
        assert_eq!(take("jdbc:x://h/d?passwordless=1"), None);
    }

    #[test]
    fn jdbc_urls_become_ours() {
        for (jdbc, ours) in [
            (
                "jdbc:sqlserver://db.example:1433;databaseName=shop;user=sa;password={p;w}d};\
                 encrypt=true;trustServerCertificate=true;loginTimeout=30",
                "sqlserver://sa:p;w}d@db.example:1433/shop?encryption=required\
                 &trust_server_certificate=true",
            ),
            (
                "jdbc:sqlserver://db;encrypt=false",
                "sqlserver://db/?encryption=off",
            ),
            (
                "jdbc:oracle:thin:@//db:1521/FREEPDB1",
                "oracle://db:1521/FREEPDB1",
            ),
            (
                "jdbc:oracle:thin:scott/tiger@db:1521:ORCL",
                "oracle://scott:tiger@db:1521/ORCL?service_type=sid",
            ),
            (
                "jdbc:oracle:thin:@tcps://db:2484/svc?wallet_location=/x",
                "oracle://db:2484/svc?tls=true",
            ),
            (
                "jdbc:sap://hana:30015/?databaseName=HXE&currentSchema=SHOP&user=sa&password=p%26w\
                 &encrypt=true&validateCertificate=false&reconnect=true",
                "hana://sa:p%26w@hana:30015/HXE?schema=SHOP&tls=true&tls_skip_verify=true",
            ),
            ("jdbc:sap://hana:443", "hana://hana:443/"),
            ("jdbc:h2:mem:x;MODE=MySQL", "h2:mem:x;MODE=MySQL"),
            ("jdbc:h2:tcp://db:9092/~/shop", "h2:tcp://db:9092/~/shop"),
            (
                "jdbc:db2://db:50000/SAMPLE:user=me;password=p w;",
                "db2://me:p%20w@db:50000/SAMPLE",
            ),
            (
                "JDBC:postgresql://h:5432/db?user=bob",
                "postgresql://h:5432/db?user=bob",
            ),
        ] {
            assert_eq!(from_jdbc_url(jdbc).as_deref(), Some(ours), "{jdbc}");
            let taken = split_url_secrets(ours, &secret_manifest(&["password"]));
            let bare = taken.map_or_else(|| ours.to_string(), |(url, _)| url);
            parse_connection_url(&bare).unwrap();
        }
        for other in [
            "postgresql://h/db",
            "jdbc:derby:x",
            "jdbc:oracle:thin:@(DESCRIPTION=(ADDRESS=(HOST=h)))",
            "é",
        ] {
            assert_eq!(from_jdbc_url(other), None, "{other}");
        }
    }

    #[test]
    fn an_oracle_url_names_its_service() {
        let mut manifest = secret_manifest(&["password"]);
        manifest.url_schemes = vec!["oracle".into()];
        manifest.fields.push(field("service", FieldType::Text));
        let mut values = BTreeMap::new();
        parse_connection_url("oracle://h/FREEPDB1")
            .unwrap()
            .apply(&manifest, &mut values);
        assert_eq!(values.get("service").map(String::as_str), Some("FREEPDB1"));
    }

    fn params(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_secure_scheme_fills_the_fields_that_ask_for_tls() {
        let choice = |key: &str, options: &[&str]| {
            let options = options.iter().map(|o| ((*o).into(), (*o).into()));
            field(key, FieldType::Choice(options.collect()))
        };
        let mut m = secret_manifest(&[]);
        m.fields = vec![
            choice("scheme", &["http", "https"]),
            choice("tls", &["disabled", "required"]),
            field("port", FieldType::Port),
        ];
        let applied = |url: &str| {
            let mut values = BTreeMap::new();
            parse_connection_url(url).unwrap().apply(&m, &mut values);
            values.into_iter().collect::<Vec<_>>()
        };
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        assert_eq!(applied("rediss://h"), [pair("tls", "required")]);
        assert_eq!(applied("redis://h"), []);
        assert_eq!(
            applied("https://h"),
            [pair("port", "443"), pair("scheme", "https")]
        );
        assert_eq!(
            applied("http://h:9200/"),
            [pair("port", "9200"), pair("scheme", "http")]
        );
    }

    #[test]
    fn parse_urls() {
        let u =
            parse_connection_url("postgresql://bob@db.example:6543/shop?sslmode=require").unwrap();
        assert_eq!(u.scheme, "postgresql");
        assert_eq!(u.user.as_deref(), Some("bob"));
        assert_eq!(u.host.as_deref(), Some("db.example"));
        assert_eq!(u.port, Some(6543));
        assert_eq!(u.database.as_deref(), Some("shop"));
        assert_eq!(u.path, None);
        assert_eq!(u.params, params(&[("sslmode", "require")]));

        let u = parse_connection_url("postgres://localhost").unwrap();
        assert_eq!(u.scheme, "postgres");
        assert_eq!(
            (u.user, u.host.as_deref(), u.port, u.database),
            (None, Some("localhost"), None, None)
        );

        let u = parse_connection_url("MySQL://root@127.0.0.1:3307/app").unwrap();
        assert_eq!(u.scheme, "mysql");
        assert_eq!(u.port, Some(3307));
        assert_eq!(u.database.as_deref(), Some("app"));

        let u = parse_connection_url("mariadb://me@maria/").unwrap();
        assert_eq!(u.scheme, "mariadb");
        assert_eq!(u.database, None);

        for url in ["sqlite:/abs/path.db", "sqlite:///abs/path.db"] {
            let u = parse_connection_url(url).unwrap();
            assert_eq!(u.scheme, "sqlite");
            assert_eq!(u.path.as_deref(), Some("/abs/path.db"), "{url}");
            assert_eq!(u.host, None);
        }
        let u = parse_connection_url("sqlite:/my%20dir/a.db").unwrap();
        assert_eq!(u.path.as_deref(), Some("/my dir/a.db"));

        let u = parse_connection_url("postgresql://[::1]:5432/db").unwrap();
        assert_eq!(u.host.as_deref(), Some("::1"));
        assert_eq!(u.port, Some(5432));

        let u = parse_connection_url("postgresql://us%40er%3A1@h/d%2Fb").unwrap();
        assert_eq!(u.user.as_deref(), Some("us@er:1"));
        assert_eq!(u.database.as_deref(), Some("d/b"));

        let u = parse_connection_url("mysql://h?ssl-mode=REQUIRED&connect_timeout=5").unwrap();
        assert_eq!(
            u.params,
            params(&[("ssl-mode", "REQUIRED"), ("connect_timeout", "5")])
        );

        assert!(parse_connection_url("not a url").is_err());
        assert!(parse_connection_url("postgresql://h:99999/db").is_err());
    }

    #[test]
    fn url_with_password_refused() {
        let message = "Remove the password from the URL; enter it in the Password field";
        for url in [
            "postgresql://bob:secret@h/db",
            "mysql://u:p@[::1]:3306",
            "postgresql://h/db?password=secret",
        ] {
            assert_eq!(
                parse_connection_url(url).unwrap_err().to_string(),
                message,
                "{url}"
            );
        }
    }

    #[test]
    fn api_keys_in_urls_are_refused_and_redacted() {
        for key in ["api_key", "api-key", "APIKEY", "%61pi%5Fkey"] {
            let url = format!("https://localhost:9200/?{key}=secret-api-credential");
            assert!(parse_connection_url(&url).is_err(), "accepted {key}");
            assert_eq!(
                redact_url(&url),
                format!("https://localhost:9200/?{key}=***")
            );
        }
    }

    #[test]
    fn malformed_url_errors_do_not_echo_credentials() {
        for url in [
            "postgresql://host/db?custom=secret-credential%ZZ",
            "postgresql://host/db?custom=secret-credential%FF",
            "postgresql://secret-credential%ZZ@host/db",
        ] {
            let error = parse_connection_url(url).unwrap_err().to_string();
            assert!(!error.contains("secret-credential"), "{error}");
        }
    }

    #[test]
    fn redact_hides_password() {
        assert_eq!(
            redact_url("postgresql://bob:secret@h:5432/db"),
            "postgresql://bob:***@h:5432/db"
        );
        assert_eq!(
            redact_url("mysql://h/db?user=a&password=pw"),
            "mysql://h/db?user=a&password=***"
        );
        assert_eq!(redact_url("postgresql://bob@h/db"), "postgresql://bob@h/db");
        assert_eq!(redact_url("sqlite:/a.db"), "sqlite:/a.db");
    }

    #[test]
    fn partial_password_never_leaks() {
        // Typing `user:password` before the `@` looks like a host and a port.
        let err = parse_connection_url("postgresql://bob:secr")
            .unwrap_err()
            .to_string();
        assert!(!err.contains("secr"), "{err}");
        assert_eq!(redact_url("postgresql://bob:secr"), "postgresql://***");
        assert_eq!(
            redact_url("postgresql://bob:secr/db"),
            "postgresql://***/db"
        );
        assert_eq!(
            redact_url("postgresql://host:5432/db"),
            "postgresql://host:5432/db"
        );
        assert_eq!(redact_url("postgresql://host:/db"), "postgresql://host:/db");
        assert_eq!(
            parse_connection_url("postgresql://host:54a2/db")
                .unwrap_err()
                .to_string(),
            "Invalid port: it must be a number from 1 to 65535"
        );
        for key in [
            "sslpassword",
            "db_passwd",
            "PWD",
            "client_secret",
            "access_token",
        ] {
            let url = format!("postgresql://h/db?{key}=hunter2");
            assert_eq!(
                parse_connection_url(&url).unwrap_err().to_string(),
                "Remove the password from the URL; enter it in the Password field",
                "{key}"
            );
            assert!(!redact_url(&url).contains("hunter2"), "{key}");
        }
    }

    #[test]
    fn redact_hides_percent_encoded_password_keys() {
        // `parse_params` decodes the key before refusing it, so `redact_url` must decode
        // it too or the error path leaves the password in plain sight.
        let url = "postgresql://h/db?pass%77ord=hunter2";
        assert_eq!(
            parse_connection_url(url).unwrap_err(),
            UrlError::PasswordRefused
        );
        let redacted = redact_url(url);
        assert!(!redacted.contains("hunter2"), "{redacted}");
    }

    #[test]
    fn redact_hides_password_suffixes_after_url_delimiters() {
        // A password containing `/` or `?` is not a valid URL, but the error path still
        // echoes the redacted text. Everything up to the last `@` may be a password.
        for url in ["postgresql://bob:pa/ss@h/db", "postgresql://bob:pa?ss@h/db"] {
            let redacted = redact_url(url);
            assert!(!redacted.contains("ss@"), "{url} -> {redacted}");
        }
    }

    #[test]
    fn fragment_is_not_part_of_a_query_value() {
        let u = parse_connection_url("postgresql://h/db?sslmode=require#frag").unwrap();
        assert_eq!(u.params, params(&[("sslmode", "require")]));
    }

    #[test]
    fn sqlite_url_with_a_host_but_no_path_keeps_the_file_name() {
        // `sqlite://foo.db` is not a SQLite URL: the authority is `foo.db` and the path is
        // empty, so either refuse it or use the name as the file.
        if let Ok(u) = parse_connection_url("sqlite://foo.db") {
            assert!(u.path.is_some(), "the file name was dropped: {u:?}");
        }
    }

    #[test]
    fn unbracketed_ipv6_is_not_split_at_the_last_colon() {
        // `::1` is an IPv6 address, not host `:` with port 1. Accept only a correct
        // parse or a refusal.
        match parse_connection_url("postgresql://::1/db") {
            Err(_) => {}
            Ok(u) => assert!(u.host.as_deref() != Some(":") || u.port != Some(1), "{u:?}"),
        }
    }

    #[test]
    fn invalid_urls_are_refused_without_echoing_secrets() {
        for url in [
            "postgresql://bob:pa/ss@h/db",
            "postgresql://bob:pa?ss@h/db",
            "postgresql://bob:pa#ss@h/db",
            "postgresql://bob:pa:ss/db",
            "postgresql://::1/db",
        ] {
            let err = parse_connection_url(url).unwrap_err().to_string();
            for secret in ["pa/ss", "pa?ss", "pa#ss", "pa:ss", "bob:"] {
                assert!(!err.contains(secret), "{url}: {err}");
            }
        }
        assert_eq!(
            redact_url("postgresql://bob:pa/ss@h/db"),
            "postgresql://bob:***@h/db"
        );
        assert_eq!(
            redact_url("postgresql://h/db?Pass%57ord=x&a=1"),
            "postgresql://h/db?Pass%57ord=***&a=1"
        );
    }

    #[test]
    fn ipv6_hosts_need_brackets() {
        assert!(parse_connection_url("postgresql://::1:5432/db").is_err());
        let u = parse_connection_url("postgresql://[fe80::1]/db").unwrap();
        assert_eq!((u.host.as_deref(), u.port), (Some("fe80::1"), None));
    }

    #[test]
    fn sqlite_urls_name_local_files_only() {
        let u = parse_connection_url("sqlite://localhost/abs/a.db").unwrap();
        assert_eq!(u.path.as_deref(), Some("/abs/a.db"));
        for url in ["sqlite://foo.db", "sqlite://host/abs/a.db"] {
            let err = parse_connection_url(url).unwrap_err().to_string();
            assert!(err.contains("sqlite:///path/to/file.db"), "{url}: {err}");
        }
        let u = parse_connection_url("sqlite:///a.db?mode=ro#x").unwrap();
        assert_eq!(u.path.as_deref(), Some("/a.db"));
        assert_eq!(u.params, params(&[("mode", "ro")]));
    }

    fn field(key: &str, ty: FieldType) -> FieldSpec {
        FieldSpec {
            free_form: false,
            key: key.into(),
            label: key.into(),
            ty,
            default: None,
            required: false,
            secret: false,
            group: "Main".into(),
        }
    }

    #[test]
    fn apply_fills_matching_fields() {
        let manifest = crate::manifest::DriverManifest {
            id: "pg".into(),
            name: "PG".into(),
            family: Family::Relational,
            capabilities: Capabilities::default(),
            fields: vec![
                field("host", FieldType::Text),
                field("port", FieldType::Port),
                field("database", FieldType::Text),
                field("user", FieldType::Text),
                field(
                    "ssl_mode",
                    FieldType::Choice(vec![
                        ("disable".into(), "Disable".into()),
                        ("verify_full".into(), "Verify full".into()),
                    ]),
                ),
            ],
            dialect: "pg".into(),
            url_schemes: vec!["postgresql".into()],
            default_port: Some(5432),
            editing: None,
        };
        let mut values = std::collections::BTreeMap::new();
        values.insert("host".to_string(), "old".to_string());
        parse_connection_url("postgresql://bob@db:6543/shop?sslmode=VERIFY-FULL&x=1")
            .unwrap()
            .apply(&manifest, &mut values);
        assert_eq!(values["host"], "db");
        assert_eq!(values["port"], "6543");
        assert_eq!(values["database"], "shop");
        assert_eq!(values["user"], "bob");
        assert_eq!(values["ssl_mode"], "verify_full");
        assert!(!values.contains_key("x"));

        // Whatever went nowhere is given back as it was written.
        let mut fewer = manifest.clone();
        fewer
            .fields
            .retain(|f| f.key == "host" || f.key == "ssl_mode");
        let unused = parse_connection_url("postgresql://bob@db:1/shop?sslmode=odd&x=1")
            .unwrap()
            .apply(&fewer, &mut values);
        assert_eq!(unused, ["port 1", "user bob", "/shop", "sslmode=odd", "x"]);
    }

    #[test]
    fn sql_server_calls_its_encryption_encrypt() {
        let mut manifest = secret_manifest(&[]);
        let options = ["required", "login_only", "off"].map(|o| (o.to_string(), o.to_string()));
        manifest.fields = vec![field("encryption", FieldType::Choice(options.to_vec()))];
        for (value, stored) in [
            ("true", "required"),
            ("strict", "required"),
            ("false", "off"),
        ] {
            let mut values = BTreeMap::new();
            let url = format!("sqlserver://h?encrypt={value}");
            let unused = parse_connection_url(&url)
                .unwrap()
                .apply(&manifest, &mut values);
            assert_eq!(values["encryption"], stored);
            assert_eq!(unused, Vec::<String>::new());
        }
    }

    #[test]
    fn several_hosts_are_not_an_address() {
        for url in ["mongodb://a:27017,b:27017/shop", "postgresql://u@a,b/shop"] {
            assert_eq!(parse_connection_url(url), Err(UrlError::SeveralHosts));
        }
    }

    #[test]
    fn nothing_is_left_of_a_login_without_a_user() {
        let (url, _) = split_url_secrets("redis://:pw@h:6380/3", &secret_manifest(&["password"]))
            .expect("a password");
        assert_eq!(url, "redis://h:6380/3");
    }
}
