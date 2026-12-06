//! Maven repository protocol: POM parsing, artifact download, checksum
//! verification, local cache, and authentication.
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

pub mod aar;
pub mod auth;
pub mod cache;
pub mod checksum;
pub mod download;
pub mod metadata;
pub mod module;
pub mod pom;
pub mod publish;
pub mod repository;
