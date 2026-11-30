//! `petal-browser` executable entrypoint with single `#[global_allocator]` registration.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod desktop;

use std::process::ExitCode;

use petal_browser::allocator::PetalAllocator;
use petal_browser::cli::{CliAction, format_help_text, format_version_banner, parse_args};
use petal_browser::run_default_bootstrap;

#[global_allocator]
static GLOBAL_ALLOCATOR: PetalAllocator = PetalAllocator;

fn main() -> ExitCode {
    let action = parse_args(std::env::args().skip(1));
    #[cfg(windows)]
    if !matches!(action, Ok(CliAction::Browse)) {
        petal_ui::platform::win32::attach_parent_console();
    }

    match action {
        #[cfg(windows)]
        Ok(CliAction::Browse) => match desktop::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("petal-browser: {e}");
                ExitCode::FAILURE
            }
        },
        Ok(CliAction::PrintVersion) => {
            println!("{}", format_version_banner());
            ExitCode::SUCCESS
        }
        Ok(CliAction::PrintHelp) => {
            print!("{}", format_help_text());
            ExitCode::SUCCESS
        }
        Ok(CliAction::RunBootstrap) => match run_default_bootstrap() {
            Ok(summary) => {
                println!("{summary}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("petal-browser startup error: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("error: {err}\n\n{}", format_help_text());
            ExitCode::from(2)
        }
    }
}
