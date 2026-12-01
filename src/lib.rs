//! Headless core of the Pakpos HTTP client.
//!
//! This crate contains the domain model, open-collection session aggregate,
//! protocol adapters, HTTP execution, response processing, and SQLite
//! persistence. GPUI application models and views live in the binary crate so
//! these modules remain usable by headless library and integration tests.

pub mod body_format;
pub mod collections;
pub mod config;
pub mod curl;
mod html_format;
pub mod interchange;
pub mod models;
pub mod net;
pub mod openapi;
pub mod postman;
pub mod response;
pub mod session;
pub mod storage;
