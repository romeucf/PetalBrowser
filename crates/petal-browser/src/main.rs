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
    if !matches!(action, Ok(CliAction::Browse { .. })) {
        petal_ui::platform::win32::attach_parent_console();
    }

    match action {
        #[cfg(windows)]
        Ok(CliAction::Browse { urls, new_window }) => browse(&urls, new_window),
        #[cfg(windows)]
        Ok(CliAction::RegisterDefaultBrowser) => {
            match petal_ui::platform::win32::register_default_browser() {
                Ok(()) => {
                    println!("Petal Browser registered as an eligible Windows browser.");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("petal-browser default-browser registration error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        #[cfg(windows)]
        Ok(CliAction::SetDefaultBrowser) => {
            match petal_ui::platform::win32::open_default_browser_settings() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("petal-browser default-browser settings error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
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

#[cfg(windows)]
fn browse(urls: &[String], new_window: bool) -> ExitCode {
    use petal_core::StorageError;
    use petal_ui::platform::win32::{
        show_launch_error, try_forward_new_window_to_running_instance,
        try_forward_urls_to_running_instance,
    };

    loop {
        let forwarded = if new_window {
            try_forward_new_window_to_running_instance(urls)
        } else {
            try_forward_urls_to_running_instance(urls)
        };
        if forwarded {
            return ExitCode::SUCCESS;
        }
        let Err(err) = desktop::run(urls) else {
            return ExitCode::SUCCESS;
        };
        eprintln!("petal-browser: {err}");
        let profile_locked = err.downcast_ref() == Some(&StorageError::DatabaseBusy);
        let retry = if profile_locked {
            show_launch_error(
                "Petal could not open your profile because its database is locked. Close any other Petal Browser windows, including older copies, then choose Retry.",
                true,
            )
        } else {
            show_launch_error(
                &format!("Petal Browser encountered an error.\n\n{err}"),
                false,
            )
        };
        if !retry {
            return ExitCode::FAILURE;
        }
    }
}
