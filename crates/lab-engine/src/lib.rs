//! The machine-wide image lab engine (ADR 0066): wire types, codes and the async client the app frontends
//! use. The daemon itself is the `tower-labd` binary of this crate.

#[cfg(feature = "client")]
pub mod client;
pub mod codes;
pub mod wire;
