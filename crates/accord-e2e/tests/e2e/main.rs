//! Black-box end-to-end tests of Accord: the real `accordd`, the real
//! `accord` CLI and scripted fake workers that speak MCP.
//!
//! Run with `cargo test -p accord-e2e` (the tests are I/O bound; more threads
//! than cores help: `-- --test-threads=12`).

mod adv;
mod communication;
mod consult_chain;
mod custom_kinds;
mod data_flow;
mod defect;
mod design;
mod exception;
mod failure;
mod happy;
mod harness;
mod interfaces;
mod kv;
mod manager_role;
mod mcp;
mod misc;
mod plans;
mod question;
mod review;
mod selector;
mod support;
mod tickets_flow;
mod typed_data;
