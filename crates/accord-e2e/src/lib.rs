//! The black-box end-to-end suite for Accord.
//!
//! The tests in `tests/e2e` start the real `accordd`, drive it through the
//! real `accord` CLI and let [`scenario`]-driven fake workers (the
//! `fakeworker` binary) play the agents. This library holds the part the
//! tests and the fake worker share: the scenario format and the trace the
//! fake worker leaves behind.

#![forbid(unsafe_code)]

pub mod scenario;
