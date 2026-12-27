//! Shared collection, analysis and storage for the CLI and desktop client.
pub mod alerts;
pub mod analysis;
#[cfg(feature = "app")]
pub mod app;
pub mod cadence;
pub mod collect;
pub mod config;
pub mod control;
pub mod db;
pub mod engine;
pub mod events;
pub mod history;
pub mod inventory;
pub mod model;
pub mod notify;
pub mod process;
#[cfg(windows)]
pub mod protection;
pub mod query;
pub mod schedule;
pub mod smart;
