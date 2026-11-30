//! `petal-browser` executable entrypoint with single `#[global_allocator]` registration.

#[cfg(windows)]
mod desktop;

use std::process::ExitCode;

use petal_browser::allocator::PetalAllocator;
use petal_browser::cli::{CliAction, format_help_text, format_version_banner, parse_args};
use petal_browser::run_default_bootstrap;

#[global_allocator]
static GLOBAL_ALLOCATOR: PetalAllocator = PetalAllocator;

fn main() -> ExitCode {
    match parse_args(std::env::args().skip(1)) {
        #[cfg(windows)]
        Ok(CliAction::Browse) => match desktop::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                petal_ui::platform::win32::show_error(&e.to_string());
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
