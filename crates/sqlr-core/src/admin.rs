//! Server administration: users and roles, grants, sessions, locks, server properties and
//! statistics (spec §8.4). Declared here so drivers implement one trait; every method has
//! a default that reports the feature as unsupported.

use std::fmt;

use crate::error::{DriverError, ErrorKind};
use crate::schema::{ObjectKind, ObjectRef};
use crate::table::TableRef;

/// What previews, reports and confirmations show in place of a password.
pub const PASSWORD_MASK: &str = "********";

/// A password typed into a form. `Debug` never prints it, and nothing serializes it: it
/// lives in memory until the statement that sets it runs.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Password(String);

impl Password {
    /// A password holding `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The mask previews show ([`PASSWORD_MASK`]).
    pub fn masked() -> Self {
        Self(PASSWORD_MASK.to_string())
    }

    /// The password itself, for the statement that sets it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(\"********\")")
    }
}

/// A role or user. `host` is MySQL's `'user'@'host'` part.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoleDef {
    /// Role or user name.
    pub name: String,
    /// Whether the role can log in.
    pub login: bool,
    /// Whether the role bypasses permission checks.
    pub superuser: bool,
    /// Whether the role can create databases.
    pub create_db: bool,
    /// Whether the role can create other roles.
    pub create_role: bool,
    /// Whether the role inherits the privileges of the roles it is a member of.
    pub inherit: bool,
    /// Whether the role can start replication.
    pub replication: bool,
    /// Maximum concurrent connections; `None` for no limit.
    pub connection_limit: Option<i32>,
    /// Expiry of the password or account, as the server prints it.
    pub valid_until: Option<String>,
    /// The roles this one is a member of, as their [`RoleDef::grantee`] names.
    pub member_of: Vec<String>,
    /// Host part of a MySQL `'user'@'host'` account.
    pub host: Option<String>,
    /// Driver-specific attributes (account locking, plugin, resource limits...).
    pub options: Vec<(String, String)>,
    /// A new password: set only to change it, never loaded from the server.
    pub password: Option<Password>,
    /// Remove the role's password (PostgreSQL `PASSWORD NULL`); never loaded.
    pub clear_password: bool,
}

impl RoleDef {
    /// How grants and memberships name this role: its name, or `name@host` for a MySQL
    /// account.
    pub fn grantee(&self) -> String {
        match &self.host {
            Some(host) => format!("{}@{host}", self.name),
            None => self.name.clone(),
        }
    }

    /// A role the server defines for itself (PostgreSQL's `pg_*`, flagged by the driver
    /// with the option `predefined`): roles can join it, but it is not managed.
    pub fn is_predefined(&self) -> bool {
        self.options
            .iter()
            .any(|(k, v)| k == "predefined" && v == "true")
    }

    /// The role with its new password (if any) replaced by [`PASSWORD_MASK`], for previews.
    pub fn masked(&self) -> RoleDef {
        RoleDef {
            password: self.password.as_ref().map(|_| Password::masked()),
            ..self.clone()
        }
    }
}

/// `grantee` split into a name and a host at its last `@` (MySQL accounts); no host when
/// it has none.
pub fn split_grantee(grantee: &str) -> (&str, Option<&str>) {
    match grantee.rsplit_once('@') {
        Some((name, host)) => (name, Some(host)),
        None => (grantee, None),
    }
}

/// One privilege of `grantee` on `object`. In [`Admin::grant_ddl`]'s `revoke` list,
/// `grantable` revokes only the right to grant it on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Grant {
    /// The role or user that holds the privilege.
    pub grantee: String,
    /// The object the privilege applies to.
    pub object: ObjectRef,
    /// The privilege as the catalog spells it (`SELECT`).
    pub privilege: String,
    /// Whether the grantee may grant the privilege on (`WITH GRANT OPTION`).
    pub grantable: bool,
}

/// A privilege as the server's catalog spells it: a non-empty run of uppercase words
/// (`SELECT`, `REFERENCES`, `TRIGGER`). Rows that are not (a stray sentence, an empty
/// field) are not privileges and are left out of the grouped statements.
fn privilege_word(privilege: &str) -> bool {
    !privilege.is_empty()
        && privilege
            .chars()
            .all(|c| c.is_ascii_uppercase() || c == ' ')
}

/// `grants` grouped by object, grantee and grant option, in order of first appearance.
/// The same grouping answers `GRANT` and `REVOKE` in every driver that lists privileges.
pub fn grouped_grants(grants: &[Grant]) -> Vec<(&ObjectRef, &str, bool, Vec<&str>)> {
    let mut out: Vec<(&ObjectRef, &str, bool, Vec<&str>)> = Vec::new();
    for g in grants.iter().filter(|g| privilege_word(&g.privilege)) {
        match out
            .iter_mut()
            .find(|(o, e, a, _)| **o == g.object && *e == g.grantee && *a == g.grantable)
        {
            Some((_, _, _, privileges)) => privileges.push(&g.privilege),
            None => out.push((&g.object, &g.grantee, g.grantable, vec![&g.privilege])),
        }
    }
    out
}

/// One session on the server, as the Operations panel lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionInfo {
    /// The server's id of the session.
    pub id: String,
    /// User the session logged in as.
    pub user: String,
    /// Database the session is connected to.
    pub database: Option<String>,
    /// Client application or host.
    pub client: Option<String>,
    /// Session state (`idle`, `active`...).
    pub state: String,
    /// What the session waits for, when it waits.
    pub wait: Option<String>,
    /// Statement the session runs or ran last.
    pub query: Option<String>,
    /// When the session started, in epoch milliseconds.
    pub started_ms: Option<i64>,
    /// When the current statement started, in epoch milliseconds.
    pub query_started_ms: Option<i64>,
    /// One of this app's own sessions on the connection.
    pub own: bool,
}

impl SessionInfo {
    /// The session runs nothing (`idle`; MySQL's `Sleep`).
    pub fn is_idle(&self) -> bool {
        self.state == "idle"
    }
}

/// A lock held or awaited by a session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockInfo {
    /// The session that holds or awaits the lock.
    pub session: String,
    /// The sessions this lock waits for (empty for a granted lock).
    pub blocked_by: Vec<String>,
    /// Lock mode as the server names it.
    pub mode: String,
    /// The locked object, when the server reports one.
    pub object: Option<String>,
    /// Whether the lock is granted rather than waited for.
    pub granted: bool,
}

/// One server setting or status value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerProperty {
    /// Property name.
    pub name: String,
    /// Current value, as text.
    pub value: String,
    /// Unit of the value (`ms`, `kB`).
    pub unit: Option<String>,
    /// Group the server files it under.
    pub category: Option<String>,
    /// What it controls.
    pub description: Option<String>,
    /// Where the value comes from (default, config file, session).
    pub source: Option<String>,
}

/// Size and activity figures of one table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableStats {
    /// The table.
    pub table: TableRef,
    /// Estimated row count.
    pub rows_estimate: Option<i64>,
    /// Size of the table with its indexes and storage, in bytes.
    pub total_bytes: Option<i64>,
    /// Size of the table data, in bytes.
    pub table_bytes: Option<i64>,
    /// Size of the indexes, in bytes.
    pub index_bytes: Option<i64>,
    /// Last vacuum/analyze, scans, fragmentation…
    pub extra: Vec<(String, String)>,
}

/// The role attributes a driver reads and writes; the role form shows only these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoleField {
    /// Whether the role can log in.
    Login,
    /// Whether the role is a superuser.
    Superuser,
    /// Whether the role can create databases.
    CreateDb,
    /// Whether the role can create roles.
    CreateRole,
    /// Whether the role inherits privileges.
    Inherit,
    /// Whether the role can start replication.
    Replication,
    /// The connection limit.
    ConnectionLimit,
    /// The expiry date.
    ValidUntil,
    /// The roles this one is a member of.
    MemberOf,
    /// The password.
    Password,
}

/// What a driver's [`Admin`] implements; panels the driver does not support stay hidden.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdminSupport {
    /// Role listing and editing.
    pub roles: bool,
    /// Privilege listing and grant editing.
    pub grants: bool,
    /// The session list and its cancel and terminate actions.
    pub sessions: bool,
    /// The lock list.
    pub locks: bool,
    /// Server properties and database sizes.
    pub properties: bool,
    /// Table statistics.
    pub statistics: bool,
    /// The privileges that can be granted on each object kind.
    pub privileges: Vec<(ObjectKind, Vec<String>)>,
    /// The role attributes the role form edits.
    pub role_fields: Vec<RoleField>,
    /// Roles are `user@host` accounts (MySQL): the form asks for the host.
    pub hosts: bool,
    /// Only a role without a host can be granted to others (MariaDB); MySQL and PostgreSQL
    /// grant any account.
    pub members_of_roles_only: bool,
}

impl AdminSupport {
    /// The privileges of `kind`; empty when none can be granted on it.
    pub fn privileges_of(&self, kind: ObjectKind) -> &[String] {
        self.privileges
            .iter()
            .find(|(k, _)| *k == kind)
            .map_or(&[], |(_, p)| p.as_slice())
    }
}

fn unsupported(what: &str) -> DriverError {
    DriverError::new(ErrorKind::Unsupported, format!("{what} are not supported"))
}

/// Server administration of a connection: roles, grants, sessions, locks, properties and statistics. Every method defaults to reporting the feature as unsupported.
#[async_trait::async_trait]
pub trait Admin: Send + Sync {
    /// Which administration panels the driver implements.
    fn supports(&self) -> AdminSupport {
        AdminSupport::default()
    }
    /// The user this connection logged in as, as [`RoleDef::grantee`] names it; dropping it
    /// asks twice.
    fn current_user(&self) -> Option<String> {
        None
    }
    /// The server's ids of this connection's own sessions (sessions it marks `own`).
    fn session_ids(&self) -> Vec<String> {
        Vec::new()
    }
    /// What stops a running snapshot early (a long statistics read), when the driver can.
    fn snapshot_cancel(&self) -> Option<std::sync::Arc<dyn crate::driver::CancelHandle>> {
        None
    }
    /// The roles and users of the server.
    async fn roles(&self) -> Result<Vec<RoleDef>, DriverError> {
        Err(unsupported("roles"))
    }
    /// The privileges, optionally of one `grantee` or on one `object`.
    async fn grants(
        &self,
        _grantee: Option<&str>,
        _object: Option<&ObjectRef>,
    ) -> Result<Vec<Grant>, DriverError> {
        Err(unsupported("grants"))
    }
    /// Statements that create (`before` is `None`) or alter a role.
    fn role_ddl(&self, _before: Option<&RoleDef>, _after: &RoleDef) -> Vec<String> {
        Vec::new()
    }
    /// Statements that drop `role`.
    fn drop_role_ddl(&self, _role: &RoleDef) -> Vec<String> {
        Vec::new()
    }
    /// Statements that apply `add` and revoke `revoke`.
    fn grant_ddl(&self, _add: &[Grant], _revoke: &[Grant]) -> Vec<String> {
        Vec::new()
    }
    /// The sessions connected to the server.
    async fn sessions(&self) -> Result<Vec<SessionInfo>, DriverError> {
        Err(unsupported("sessions"))
    }
    /// What [`Admin::sessions`] leaves out for this login, in words for the user; `None` when
    /// it lists every session.
    async fn sessions_note(&self) -> Result<Option<String>, DriverError> {
        Ok(None)
    }
    /// The locks held and awaited.
    async fn locks(&self) -> Result<Vec<LockInfo>, DriverError> {
        Err(unsupported("locks"))
    }
    /// Cancels the running query of session `id` (`pg_cancel_backend`, `KILL QUERY`).
    /// With `started_ms` (its [`SessionInfo::started_ms`]), a session with that id that
    /// started at another time (a reused id) is left alone and the call fails.
    async fn cancel_session(&self, _id: &str, _started_ms: Option<i64>) -> Result<(), DriverError> {
        Err(unsupported("sessions"))
    }
    /// Ends session `id` (`pg_terminate_backend`, `KILL`); `started_ms` as for
    /// [`Admin::cancel_session`].
    async fn terminate_session(
        &self,
        _id: &str,
        _started_ms: Option<i64>,
    ) -> Result<(), DriverError> {
        Err(unsupported("sessions"))
    }
    /// The server's settings and status values.
    async fn properties(&self) -> Result<Vec<ServerProperty>, DriverError> {
        Err(unsupported("server properties"))
    }
    /// The size in bytes of each database.
    async fn database_sizes(&self) -> Result<Vec<(String, i64)>, DriverError> {
        Err(unsupported("database sizes"))
    }
    /// Size and activity figures of the tables, optionally of one `schema`.
    async fn table_stats(&self, _schema: Option<&str>) -> Result<Vec<TableStats>, DriverError> {
        Err(unsupported("table statistics"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_never_show_in_debug() {
        let role = RoleDef {
            name: "app".into(),
            password: Some(Password::new("hunter2")),
            ..Default::default()
        };
        let printed = format!("{role:?}");
        assert!(!printed.contains("hunter2"), "{printed}");
        assert_eq!(role.password.as_ref().unwrap().expose(), "hunter2");
        assert_eq!(
            role.masked().password.unwrap().expose(),
            PASSWORD_MASK,
            "previews show the mask"
        );
        assert_eq!(RoleDef::default().masked().password, None);
    }

    fn grant(object: &str, grantee: &str, privilege: &str, grantable: bool) -> Grant {
        Grant {
            grantee: grantee.into(),
            object: ObjectRef::relation(
                ObjectKind::Table,
                &TableRef {
                    database: None,
                    schema: Some("public".into()),
                    name: object.into(),
                },
            ),
            privilege: privilege.into(),
            grantable,
        }
    }

    #[test]
    fn grants_group_by_object_grantee_and_option() {
        let grants = vec![
            grant("a", "ann", "SELECT", false),
            grant("a", "ann", "INSERT", false),
            grant("a", "ann", "SELECT", true),
            grant("b", "ann", "SELECT", false),
            grant("a", "bob", "SELECT", false),
            grant("a", "ann", "", false),
            grant("a", "ann", "not a privilege", false),
        ];
        let grouped = grouped_grants(&grants);
        assert_eq!(grouped.len(), 4);
        assert_eq!(grouped[0].0.name, "a");
        assert_eq!(grouped[0].1, "ann");
        assert!(!grouped[0].2);
        assert_eq!(grouped[0].3, ["SELECT", "INSERT"]);
        assert!(grouped[1].2);
        assert_eq!(grouped[1].3, ["SELECT"]);
        assert_eq!(grouped[2].0.name, "b");
        assert_eq!(grouped[3].1, "bob");
    }

    #[test]
    fn grantees_name_mysql_accounts_with_their_host() {
        let mut role = RoleDef {
            name: "a@b".into(),
            ..Default::default()
        };
        assert_eq!(role.grantee(), "a@b");
        role.host = Some("%".into());
        assert_eq!(role.grantee(), "a@b@%");
        assert_eq!(split_grantee("a@b@%"), ("a@b", Some("%")));
        assert_eq!(split_grantee("plain"), ("plain", None));
    }
}
