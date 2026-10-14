// SPDX-License-Identifier: GPL-2.0-or-later
//! The console launcher for `vgmstudio.exe`, shipped beside it as `vgmstudio.com`.
//!
//! A release `vgmstudio.exe` is GUI-subsystem so double-clicking it does not
//! flash a console window, and an interactive shell does not wait for a
//! GUI-subsystem process: the prompt comes back at once and a subcommand's
//! output lands on top of it. This launcher is console-subsystem, so a shell
//! does wait for it, and it in turn waits for `vgmstudio.exe`. Both `cmd` and
//! PowerShell try `PATHEXT` in order, and `.COM` comes before `.EXE`, so typing
//! `vgmstudio` runs this launcher and `vgmstudio.exe` still opens the GUI from
//! Explorer -- the `devenv.com` arrangement. `tools/build-release.ps1` does the
//! copy to `vgmstudio.com`; Cargo cannot name a binary that.
//!
//! The child inherits the launcher's standard handles, so redirection and pipes
//! reach it unchanged, and its exit code becomes the launcher's. Only a GUI
//! launch (no subcommand) is not waited for, so `vgmstudio song.vgm` hands the
//! prompt straight back as it always has.

// The workspace denies (not forbids) `unsafe_code` so a module like this one
// can opt out: ignoring Ctrl+C is one FFI call.
#![allow(unsafe_code)]

use std::path::PathBuf;
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use clap::Parser;
use vgms_app::cli::Cli;

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err:?}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let target = gui_executable()?;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // The same parse `vgmstudio.exe` makes, so "is this the GUI?" has one
    // answer. A parse error (or `--help`) is a console run: the child prints it.
    let gui = matches!(
        Cli::try_parse_from(std::iter::once("vgmstudio".into()).chain(args.iter().cloned())),
        Ok(Cli { command: None, .. })
    );

    let mut child = Command::new(&target)
        .args(&args)
        .spawn()
        .with_context(|| format!("starting {}", target.display()))?;
    if gui {
        return Ok(ExitCode::SUCCESS);
    }

    // Ctrl+C reaches every process on the console, the child included; it
    // decides whether to stop, and this launcher reports how it ended. Exiting
    // here first would hand the prompt back under the child's last output.
    ignore_ctrl_c();
    let status = child
        .wait()
        .with_context(|| format!("waiting for {}", target.display()))?;
    // `ExitCode` holds only a byte; `exit` passes the child's code through whole.
    std::process::exit(status.code().unwrap_or(1));
}

/// `vgmstudio.exe` beside this launcher, whatever the launcher is named.
fn gui_executable() -> Result<PathBuf> {
    let me = std::env::current_exe().context("finding this launcher's path")?;
    let target = me.with_file_name(format!("vgmstudio{}", std::env::consts::EXE_SUFFIX));
    // A launcher copied over `vgmstudio.exe` would start itself forever.
    if same_file(&me, &target) {
        bail!(
            "{} is the console launcher; it must sit beside vgmstudio.exe, not replace it",
            me.display()
        );
    }
    if !target.is_file() {
        bail!("{} not found beside the launcher", target.display());
    }
    Ok(target)
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(windows)]
fn ignore_ctrl_c() {
    // SAFETY: a null handler with `TRUE` is the documented way to make this
    // process ignore Ctrl+C; it touches no memory of ours.
    unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 1) };
}

#[cfg(not(windows))]
fn ignore_ctrl_c() {}
