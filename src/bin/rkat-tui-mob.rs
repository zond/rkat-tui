//! `rkat-tui-mob` binary entry point: the workspace's mob
//! daemon, serving Meerkat's JSON-RPC methods over loopback TCP.

use clap::Parser;
use rkat_tui::{DaemonCli, run_daemon};
use std::process::ExitCode;

const BINARY_NAME: &str = "rkat-tui-mob";

fn main() -> ExitCode {
    // SAFETY: the first statement of main: no other thread exists yet and
    // nothing has used SQLite, as the switch requires.
    #[allow(unsafe_code)]
    let _ = unsafe { meerkat_sqlite::disable_memory_statistics_at_process_start() };
    let cli = DaemonCli::parse();
    // The binary's pages, read ahead in one sequential pass on a thread of
    // its own: the start's page faults then find them in memory instead of
    // reading them one at a time (a start after the page cache lost them).
    if let Ok(exe) = std::env::current_exe() {
        drop(rkat_tui::read_ahead(exe));
    }
    match meerkat_runtime::host_stack::run_host(BINARY_NAME, || async move {
        match run_daemon(cli).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{BINARY_NAME}: {err}");
                ExitCode::FAILURE
            }
        }
    }) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("{BINARY_NAME}: {err}");
            ExitCode::from(2)
        }
    }
}
