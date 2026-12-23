//! Capability-driven Web bridge for the native `rpi --mode rpc` host.

#![forbid(unsafe_code)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

mod assets;
pub mod config;
mod desktop;
mod file_links;
mod plugin;
mod prompt_suggest;
pub mod relay;
mod server;
mod startup;
mod updates;
mod web_docs;
mod web_file;

pub use relay::RelayConfig;
pub use server::{run, run_with_host_area, AppConfig};
