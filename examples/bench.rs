//! Benchmark helper: compress one file in-process and print JSON with timing and peak memory.
//! Run once per file (fresh process) so the peak working set belongs to that file alone:
//! `cargo run --release --example bench -- <file> [eco|balanced|maximum] [smallest|png|webp] [write-output-to]`
use mediacompact::compression;
use mediacompact::config::{Config, Effort, Format};
use std::time::Instant;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

fn peak_ws_mb() -> f64 {
    // SAFETY: out-struct sized as the API requires.
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb);
        c.PeakWorkingSetSize as f64 / (1024.0 * 1024.0)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = &args[1];
    let mut cfg = Config::default();
    cfg.eligibility.min_input_kb = 0;
    cfg.eligibility.min_savings_kb = 0;
    cfg.eligibility.min_savings_percent = 0;
    cfg.resources.memory_mb = 512; // measure the codecs themselves, not the memory budget
    cfg.effort = args
        .get(2)
        .and_then(|s| Effort::parse(s))
        .unwrap_or(Effort::Eco);
    cfg.format = args
        .get(3)
        .and_then(|s| Format::parse(s))
        .unwrap_or(Format::SmallestCompatible);
    let bytes = std::fs::read(path).unwrap();
    let write_to = args.get(4).filter(|s| s.as_str() != "-");
    if let Some(m) = args
        .get(5)
        .and_then(|s| mediacompact::config::Mode::parse(s))
    {
        cfg.mode = m;
    }
    if let Some(r) = args.get(6).and_then(|s| s.parse().ok()) {
        cfg.quality.reduction_percent = r;
    }
    let before = peak_ws_mb();
    let t = Instant::now();
    let result = compression::compress(&bytes, &cfg);
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    if let (Ok(c), Some(p)) = (&result, write_to) {
        std::fs::write(p, &c.data).unwrap();
    }
    let (status, out, fmt) = match &result {
        Ok(c) => ("compressed", c.data.len(), c.format.ext()),
        Err(e) => (
            match e {
                compression::Reject::Skipped(_) => "skipped",
                compression::Reject::Deferred(_) => "deferred",
                _ => "error",
            },
            0,
            "-",
        ),
    };
    println!(
        "{{\"file\":{:?},\"status\":\"{status}\",\"format\":\"{fmt}\",\"in\":{},\"out\":{out},\"psnr\":{},\"ms\":{ms:.0},\"peak_ws_mb\":{:.1},\"baseline_ws_mb\":{before:.1}}}",
        std::path::Path::new(path)
            .file_name()
            .unwrap()
            .to_string_lossy(),
        bytes.len(),
        result
            .as_ref()
            .ok()
            .and_then(|c| c.psnr)
            .map_or("null".to_string(), |p| format!("{p:.1}")),
        peak_ws_mb()
    );
}
