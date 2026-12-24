//! Native SQL Server driver for sqlr (`tiberius` over rustls).

#![cfg_attr(not(test), deny(clippy::unwrap_used))]

mod browse;
mod catalog;
mod connect;
mod ddl_gen;
mod describe;
mod dialect;
mod errors;
mod execute;
mod introspect;
mod manifest;
mod messages;
mod syntax;
mod types;

pub use connect::{MsConnection, SqlServerDriver};
pub use dialect::MsDialect;
pub use syntax::{TSQL_FUNCTIONS, TSQL_KEYWORDS, TSQL_RESERVED, tsql_syntax};

pub(crate) use errors::map_error;
