//! The wire contract. Everything in `spec/` that a machine reads is generated from this crate.

pub mod ask;
pub mod builder;
pub mod common;
pub mod confirmation;
pub mod contracts;
pub mod erasure;
pub mod error;
pub mod event;
pub mod identity;
pub mod ids;
pub mod inbox;
pub mod lifecycle;
#[cfg(feature = "spec")]
pub mod openapi;
pub mod operation;
pub mod org;
pub mod request;
pub mod runtime;
pub mod signing;
#[cfg(feature = "spec")]
pub mod spec;
pub mod trigger;
pub mod usage;
pub mod values;
pub mod view;
pub mod work;

pub const PRODUCT_NAME: &str = "Chrono Guild";
pub const CONTRACT_VERSION: &str = "1.2.0";
