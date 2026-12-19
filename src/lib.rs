//! MediaCompact: offline, lossless image optimizer for Windows.
//!
//! `config`, `compression`, `job` and `storage` are portable core logic with no UI or event
//! code. `engine`, `worker`, `resources`, `ipc` and `app` use Win32.

// `chunks_exact(4)` over RGBA buffers reads clearer than `as_chunks` and works on older toolchains.
#![allow(clippy::chunks_exact_to_as_chunks)]

pub mod app;
pub mod cli;
pub mod compression;
pub mod config;
pub mod engine;
pub mod external;
pub mod ipc;
pub mod job;
pub mod progress;
pub mod queue;
pub mod resources;
pub mod storage;
pub mod worker;
