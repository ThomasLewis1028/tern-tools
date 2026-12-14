//! `tern-db`: a database client for Tern, drawn through the Tern Surface Protocol.
//!
//! The binary is a thin shell over this library; the modules are public so the integration tests can drive
//! the driver without a terminal.

pub mod app;
pub mod catalog;
pub mod completion;
pub mod config;
pub mod connedit;
pub mod connui;
pub mod consoles;
pub mod dialect;
pub mod discover;
pub mod discover_mssql;
pub mod driver;
pub mod edit;
pub mod export;
pub mod history;
pub mod keystore;
pub mod layout;
pub mod linediff;
pub mod meta;
pub mod paths;
pub mod prefs;
pub mod probe;
pub mod registry;
pub mod rowedit;
pub mod secrets;
pub mod sidebar;
pub mod sqlsplit;
pub mod sshconfig;
pub mod stdio;
pub mod tabs;
pub mod textbuf;
pub mod tunnel;
pub mod value;
pub mod window;
pub mod worker;
pub mod writeguard;
pub mod wsl;
