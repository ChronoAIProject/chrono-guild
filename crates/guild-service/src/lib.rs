//! The coordination service.

pub mod app;
pub mod auth;
pub mod background;
mod cx;
mod docs;
mod fault;
pub mod http;
mod identity;
pub mod keys;
pub mod kms;
pub mod nyxid;
mod org;
mod outage;
mod reindex;
#[cfg(feature = "mock")]
pub mod sample;
pub mod store;
mod turns;
pub mod vault;
mod wakes;
mod work;
