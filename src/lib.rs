//! MediaCompact: offline, lossless image optimizer for Windows.
//!
//! `config`, `compression`, `job` and `storage` are portable core logic with no UI or event
//! code. `engine`, `worker`, `resources`, `ipc` and `app` use Win32.

pub mod app;
pub mod cli;
pub mod compression;
pub mod config;
pub mod engine;
pub mod ipc;
pub mod job;
pub mod queue;
pub mod resources;
pub mod storage;
pub mod worker;
