//! Local logging and version information.
//!
//! This crate only writes to log files on the local machine. It must not gain
//! any dependency capable of sending data over the network.

mod log;

pub use log::{Guard, init_tracing};

/// Version of the running binary, taken from `APP_VERSION` at build time and
/// falling back to the crate version.
pub const VERSION: &str = match option_env!("APP_VERSION") {
    None => env!("CARGO_PKG_VERSION"),
    Some(v) => v,
};
