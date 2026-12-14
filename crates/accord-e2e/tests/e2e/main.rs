//! Black-box end-to-end tests of Accord: the real `accordd`, the real
//! `accord` CLI and scripted fake workers that speak MCP.
//!
//! Run with `cargo test -p accord-e2e` (the tests are I/O bound; more threads
//! than cores help: `-- --test-threads=12`).

mod communication;
mod custom_kinds;
mod defect;
mod design;
mod exception;
mod failure;
mod happy;
mod harness;
mod kv;
mod mcp;
mod misc;
mod plans;
mod question;
mod review;
mod selector;
mod support;
mod typed_data;
