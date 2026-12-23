//! The coordination service.

pub mod app;
mod asks;
pub mod auth;
pub mod background;
pub mod bodies;
mod cx;
mod docs;
mod events;
mod fault;
mod feeds;
pub mod http;
mod identity;
mod inbox;
pub mod keys;
pub mod kms;
mod leaders;
mod messages;
mod meters;
pub mod nyxid;
mod org;
mod outage;
mod plan;
mod reindex;
mod retention;
mod review;
pub mod ring;
#[cfg(feature = "mock")]
pub mod sample;
pub mod store;
mod streams;
mod talk;
mod teams;
mod turns;
pub mod vault;
mod waits;
mod wakes;
mod work;
