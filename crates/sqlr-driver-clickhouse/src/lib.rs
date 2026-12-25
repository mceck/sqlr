//! Bundled ClickHouse driver using the official pure Rust HTTP client.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

mod catalog;
mod error;
mod stream;

use error::map_error;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use parking_lot::Mutex;
use sqlr_core::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Notify;
use tracing::instrument::WithSubscriber;

/// Factory for native ClickHouse connections.
pub struct ClickHouseDriver {
    manifest: DriverManifest,
}
impl ClickHouseDriver {
    pub fn new() -> Arc<Self> {
        let fields = [
            ("host", "Host", FieldType::Text, Some("localhost"), true),
            ("port", "Port", FieldType::Port, Some("8123"), true),
            (
                "database",
                "Database",
                FieldType::Text,
                Some("default"),
                false,
            ),
            ("user", "User", FieldType::Text, Some("default"), false),
            ("password", "Password", FieldType::Password, None, false),
            ("tls", "TLS", FieldType::Bool, Some("false"), false),
        ]
        .into_iter()
        .map(|(key, label, ty, default, required)| FieldSpec {
            key: key.into(),
            label: label.into(),
            ty,
            default: default.map(str::to_owned),
            required,
            secret: key == "password",
            group: "Connection".into(),
            free_form: false,
        })
        .collect();
        Arc::new(Self {
            manifest: DriverManifest {
                id: "clickhouse".into(),
                name: "ClickHouse".into(),
                family: Family::Relational,
                capabilities: Capabilities {
                    tabular_query: true,
                    server_cancel: true,
                    schemas: true,
                    ssh: true,
                    ..Default::default()
                },
                fields,
                dialect: "clickhouse".into(),
                url_schemes: vec!["clickhouse".into()],
                default_port: Some(8123),
                editing: None,
            },
        })
    }
}
#[async_trait::async_trait]
impl Driver for ClickHouseDriver {
    fn manifest(&self) -> &DriverManifest {
        &self.manifest
    }
    fn dialect(&self) -> Option<Arc<dyn Dialect>> {
        Some(Arc::new(ClickHouseDialect {
            database: "default".into(),
        }))
    }
    fn dialect_for(&self, cfg: &ConnectionConfig) -> Option<Arc<dyn Dialect>> {
        Some(Arc::new(ClickHouseDialect {
            database: cfg
                .value(&self.manifest, "database")
                .filter(|s| !s.is_empty())
                .unwrap_or("default")
                .into(),
        }))
    }
    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<Arc<dyn Connection>, DriverError> {
        let value = |key| cfg.value(&self.manifest, key).filter(|s| !s.is_empty());
        let host = value("host").ok_or_else(|| {
            DriverError::new(ErrorKind::Connection, "ClickHouse host is required")
        })?;
        let port: u16 = value("port")
            .unwrap_or("8123")
            .parse()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| DriverError::new(ErrorKind::Connection, "Invalid ClickHouse port"))?;
        // Accept a host or an IPv6 literal, never a URL containing credentials or a path.
        if host
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']')))
        {
            return Err(DriverError::new(
                ErrorKind::Connection,
                "ClickHouse host must be a hostname or IP address",
            ));
        }
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.into()
        };
        let tls = value("tls") == Some("true");
        let scheme = if tls { "https" } else { "http" };
        let database = value("database").unwrap_or("default").to_owned();
        let password = secrets.0.get("password").cloned().unwrap_or_default();
        let client = new_client(tls)
            .await?
            .with_url(format!("{scheme}://{host}:{port}"))
            .with_database(&database)
            .with_user(value("user").unwrap_or("default"))
            .with_password(&password)
            // Numbers stay numbers inside arrays, maps and JSON: the rows are read as text,
            // which loses no digit.
            .with_setting("output_format_json_quote_64bit_integers", "0")
            .with_setting("output_format_json_quote_decimals", "0")
            .with_setting("output_format_json_quote_denormals", "1")
            .with_setting("output_format_decimal_trailing_zeros", "1")
            .with_product_info("sqlr", env!("CARGO_PKG_VERSION"));
        let read_only = value("read_only") == Some("true");
        let open = |client: clickhouse::Client| {
            Arc::new(ClickHouseConnection {
                client,
                password: Arc::from(password.as_str()),
                active: Arc::default(),
                dialect: ClickHouseDialect {
                    database: database.clone(),
                },
                read_only: AtomicBool::new(read_only),
            })
        };
        let connected = async {
            // An error in the middle of the rows comes as an error, not as one more row.
            // Servers before 23.9 always write it so, and do not know the setting.
            let setting = "http_write_exception_in_output_format";
            let conn = open(client.clone().with_setting(setting, "0"));
            match conn.ping().await {
                Err(error) if error.message.contains(setting) => {
                    let conn = open(client.clone());
                    conn.ping().await.map(|_| conn)
                }
                pinged => pinged.map(|_| conn),
            }
        };
        let conn = tokio::time::timeout(Duration::from_secs(15), connected)
            .await
            .map_err(|_| {
                DriverError::new(
                    ErrorKind::Timeout,
                    "The server did not answer in 15 seconds",
                )
            })??;
        Ok(conn)
    }
}

struct ClickHouseDialect {
    database: String,
}
impl Dialect for ClickHouseDialect {
    fn quote_ident(&self, ident: &str) -> String {
        format!("`{}`", ident.replace('\\', "\\\\").replace('`', "``"))
    }
    fn select_all(&self, node: &Node, limit: Option<usize>) -> Option<String> {
        if !node.kind.opens_data() || node.path.0.len() != 2 {
            return None;
        }
        let mut sql = format!(
            "SELECT * FROM {}.{}",
            self.quote_ident(&node.path.0[0]),
            self.quote_ident(&node.name)
        );
        if let Some(n) = limit {
            sql.push_str(&format!(" LIMIT {n}"));
        }
        Some(sql)
    }
    fn syntax(&self) -> Arc<SqlSyntax> {
        let mut syntax = (*SqlSyntax::ansi()).clone();
        syntax.ident_quotes = &[(b'`', b'`'), (b'"', b'"')];
        syntax.backslash_escapes = true;
        syntax.hash_comments = true;
        Arc::new(syntax)
    }
    fn string_literal(&self, text: &str) -> String {
        format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
    }
    fn read_only_sql(&self, on: bool) -> Option<String> {
        Some(format!("SET readonly = {}", u8::from(on)))
    }
    fn is_system_schema(&self, schema: &str) -> bool {
        matches!(
            schema,
            "system" | "information_schema" | "INFORMATION_SCHEMA"
        )
    }
    fn database_is_schema(&self) -> bool {
        true
    }
    fn default_schemas(&self) -> Vec<String> {
        vec![self.database.clone()]
    }
}

struct ClickHouseConnection {
    client: clickhouse::Client,
    // Only used to redact echoed server errors. This type deliberately has no Debug.
    password: Arc<str>,
    active: Active,
    dialect: ClickHouseDialect,
    read_only: AtomicBool,
}
/// The requests being read now: catalog reads run next to each other and to a query.
type Active = Arc<Mutex<Vec<Arc<Running>>>>;
struct Running {
    id: String,
    cancelled: AtomicBool,
    notify: Notify,
    client: clickhouse::Client,
    password: Arc<str>,
    /// The statement and the characters before it, for the place of an error; empty when
    /// parameters make the text the server gets another one.
    sql: String,
    skipped: usize,
}
impl Running {
    fn error(&self, error: &clickhouse::error::Error) -> DriverError {
        let mapped = map_error(error, &self.password);
        error::locate(mapped, &error.to_string(), self.skipped, &self.sql)
    }
    async fn kill(&self) -> Result<(), DriverError> {
        let sql = "KILL QUERY WHERE query_id = {sqlr_id:String} SYNC";
        tokio::time::timeout(
            Duration::from_secs(5),
            self.client
                .query(sql)
                .param("sqlr_id", &self.id)
                .execute()
                .with_subscriber(tracing::subscriber::NoSubscriber::default()),
        )
        .await
        .map_err(|_| DriverError::new(ErrorKind::Timeout, "ClickHouse cancellation timed out"))?
        .map_err(|e| map_error(&e, &self.password))
    }
}
struct QueryGuard {
    query: Arc<Running>,
    active: Active,
    finished: bool,
}
/// Registers a request while it is polled, so a cancellation reaches what runs now and not
/// a paused result.
struct ActiveRead<'a>(&'a QueryGuard);
impl Drop for ActiveRead<'_> {
    fn drop(&mut self) {
        let query = &self.0.query;
        self.0.active.lock().retain(|q| !Arc::ptr_eq(q, query));
    }
}
impl QueryGuard {
    fn activate(&self) -> ActiveRead<'_> {
        self.active.lock().push(self.query.clone());
        ActiveRead(self)
    }
}
impl Drop for QueryGuard {
    fn drop(&mut self) {
        if !self.finished
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let query = self.query.clone();
            runtime.spawn(async move {
                let _ = query.kill().await;
            });
        }
    }
}
struct ClickHouseCancel(Active);
#[async_trait::async_trait]
impl CancelHandle for ClickHouseCancel {
    async fn cancel(&self) -> Result<(), DriverError> {
        let running = self.0.lock().clone();
        for query in &running {
            query.cancelled.store(true, Ordering::SeqCst);
            query.notify.notify_one();
        }
        for query in running {
            query.kill().await?;
        }
        Ok(())
    }
}
#[async_trait::async_trait]
impl Connection for ClickHouseConnection {
    async fn ping(&self) -> Result<ServerInfo, DriverError> {
        let rows = self.rows("SELECT version()", &[]).await?;
        Ok(ServerInfo {
            product: "ClickHouse".into(),
            version: catalog::text(&rows, 0, 0)?.into(),
        })
    }
    async fn browse(&self, path: &NodePath) -> Result<Vec<Node>, DriverError> {
        self.browse_impl(path).await
    }
    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        Arc::new(ClickHouseCancel(self.active.clone()))
    }
    fn relational(&self) -> Option<&dyn RelationalConn> {
        Some(self)
    }
    fn database_name(&self) -> Option<&str> {
        Some(&self.dialect.database)
    }
    async fn connect_database(&self, database: &str) -> Result<Arc<dyn Connection>, DriverError> {
        Ok(Arc::new(Self {
            client: self.client.clone().with_database(database),
            password: self.password.clone(),
            active: Arc::default(),
            dialect: ClickHouseDialect {
                database: database.into(),
            },
            read_only: AtomicBool::new(self.read_only.load(Ordering::SeqCst)),
        }))
    }
}
#[async_trait::async_trait]
impl RelationalConn for ClickHouseConnection {
    async fn execute(&self, sql: &str) -> Result<Execution, DriverError> {
        self.execute_with(sql, &[]).await
    }
    async fn execute_with(&self, sql: &str, params: &[Value]) -> Result<Execution, DriverError> {
        let syntax = self.dialect.syntax();
        let skipped = sql[..sql.len() - sql.trim_start().len()].chars().count();
        let sql = trim_statement_in(&syntax, sql);
        let mut tokens = Vec::new();
        syntax.lex(&sql, LexState::Normal, &mut tokens);
        tokens.retain(|t| t.kind != TokenKind::Comment);
        let first = tokens
            .first()
            .map(|t| sql[t.start..t.end].to_ascii_uppercase())
            .unwrap_or_default();
        // Requests carry their own database and settings, so durable session statements
        // receive an explicit error rather than pretending their state was retained.
        if matches!(
            first.as_str(),
            "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "USE" | "SET"
        ) {
            if params.is_empty()
                && tokens.len() == 4
                && first == "SET"
                && sql[tokens[1].start..tokens[1].end].eq_ignore_ascii_case("readonly")
                && &sql[tokens[2].start..tokens[2].end] == "="
            {
                match &sql[tokens[3].start..tokens[3].end] {
                    "0" => self.read_only.store(false, Ordering::SeqCst),
                    "1" => self.read_only.store(true, Ordering::SeqCst),
                    _ => {
                        return Err(DriverError::new(
                            ErrorKind::Unsupported,
                            "Expected readonly = 0 or 1",
                        ));
                    }
                }
                return Ok(Execution::Affected(0));
            }
            let why = match first.as_str() {
                "USE" => "Each statement runs on its own, so USE has no effect. Choose the \
                          database in the connection, or write database.table."
                    .to_string(),
                "SET" => format!(
                    "Each statement runs on its own, so SET has no effect. Add the setting to \
                     the query itself: SELECT … SETTINGS {}",
                    sql[tokens[0].end..].trim()
                ),
                _ => "sqlr has no transactions on ClickHouse: each statement takes effect at \
                      once."
                    .to_string(),
            };
            return Err(DriverError::new(ErrorKind::Unsupported, why));
        }
        let located = params.is_empty().then(|| sql.to_string());
        let sql = bind_sql(&sql, &tokens, params)?;
        // The official client reserves '?' even inside literals; escape these after
        // replacing real placeholders with ClickHouse's typed server parameters.
        let mut query = self.client.query(&sql);
        for (i, value) in params.iter().enumerate() {
            let name = format!("sqlr_p{}", i + 1);
            query = match value {
                Value::Null => query.param(&name, Option::<String>::None),
                Value::Bool(v) => query.param(&name, v),
                Value::Int(v) => query.param(&name, v),
                Value::Float(v) => query.param(&name, v),
                Value::Text(v) => query.param(&name, v),
                Value::Bytes(_) => {
                    return Err(DriverError::new(
                        ErrorKind::Unsupported,
                        "ClickHouse binary parameters are not supported",
                    ));
                }
            };
        }
        if self.read_only.load(Ordering::SeqCst) {
            // 2 refuses writes like 1, and still takes `SETTINGS`.
            query = query.with_setting("readonly", "2");
        }
        let running = Arc::new(Running {
            id: uuid::Uuid::new_v4().to_string(),
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
            client: self.client.clone(),
            password: self.password.clone(),
            sql: located.unwrap_or_default(),
            skipped,
        });
        let guard = QueryGuard {
            query: running.clone(),
            active: self.active.clone(),
            finished: false,
        };
        // Upstream debug diagnostics include server error bodies, which can echo values.
        // The engine records failures under sqlr's diagnostics.include_sql policy.
        let cursor =
            tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
                query
                    .with_setting("query_id", &running.id)
                    .fetch_bytes("JSONCompactEachRowWithNamesAndTypes")
            })
            .map_err(|e| running.error(&e))?;
        stream::ClickHouseStream::open(cursor, guard).await
    }
    fn dialect(&self) -> &dyn Dialect {
        &self.dialect
    }
    async fn describe(&self, table: &TableRef) -> Result<TableInfo, DriverError> {
        self.describe_impl(table).await
    }
    fn object_ref(&self, node: &Node) -> Option<ObjectRef> {
        let [database, name] = node.path.segments() else {
            return None;
        };
        let kind = match node.kind {
            NodeKind::Table => ObjectKind::Table,
            NodeKind::View => ObjectKind::View,
            NodeKind::MaterializedView => ObjectKind::MaterializedView,
            _ => return None,
        };
        let table = TableRef {
            database: None,
            schema: Some(database.clone()),
            name: name.clone(),
        };
        Some(ObjectRef::relation(kind, &table))
    }
    async fn ddl(&self, node: &Node) -> Result<String, DriverError> {
        let object = self.object_ref(node).ok_or_else(|| {
            DriverError::new(ErrorKind::Unsupported, "Only tables and views have DDL")
        })?;
        let name = self.dialect.qualified(&object.table_ref());
        let rows = self.rows(&format!("SHOW CREATE TABLE {name}"), &[]).await?;
        Ok(format!("{};", catalog::text(&rows, 0, 0)?))
    }
    async fn catalog(&self, schema: &str) -> Result<SchemaCatalog, DriverError> {
        self.catalog_impl(schema).await
    }
}

fn bind_sql(sql: &str, tokens: &[Token], params: &[Value]) -> Result<String, DriverError> {
    if params.is_empty() {
        return Ok(sql.replace('?', "??"));
    }
    let mut bound = String::new();
    let mut end = 0;
    let mut index = 0;
    for token in tokens {
        if &sql[token.start..token.end] != "?"
            || matches!(
                token.kind,
                TokenKind::String | TokenKind::QuotedIdent | TokenKind::Comment
            )
        {
            continue;
        }
        let value = params
            .get(index)
            .ok_or_else(|| DriverError::new(ErrorKind::Other, "Too few ClickHouse parameters"))?;
        let ty = match value {
            Value::Null => "Nullable(String)",
            Value::Bool(_) => "Bool",
            Value::Int(_) => "Int64",
            Value::Float(_) => "Float64",
            Value::Text(_) | Value::Bytes(_) => "String",
        };
        bound.push_str(&sql[end..token.start].replace('?', "??"));
        index += 1;
        bound.push_str(&format!("{{sqlr_p{index}:{ty}}}"));
        end = token.end;
    }
    if index != params.len() {
        return Err(DriverError::new(
            ErrorKind::Other,
            "ClickHouse parameter count does not match placeholders",
        ));
    }
    bound.push_str(&sql[end..].replace('?', "??"));
    Ok(bound)
}

/// The library's client. With TLS, making it reads the certificates of this computer, which
/// can take a while, and panics when they cannot be read.
async fn new_client(tls: bool) -> Result<clickhouse::Client, DriverError> {
    if !tls {
        // As the library makes its own.
        let mut connector = HttpConnector::new();
        connector.set_keepalive(Some(Duration::from_secs(60)));
        let http = hyper_util::client::legacy::Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(2))
            .build(connector);
        return Ok(clickhouse::Client::with_http_client(http));
    }
    let made = tokio::task::spawn_blocking(|| {
        // A failure told to the user, not an incident.
        let _scope = sqlr_core::panic_scope::EngineTaskScope::enter();
        std::panic::catch_unwind(clickhouse::Client::default).ok()
    });
    made.await.ok().flatten().ok_or_else(|| {
        DriverError::new(
            ErrorKind::Connection,
            "The certificates of this computer could not be read: try again",
        )
    })
}

fn invalid() -> DriverError {
    DriverError::new(ErrorKind::Protocol, "Invalid ClickHouse tabular response")
}
