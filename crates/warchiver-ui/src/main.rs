//! Warchiver front-end: Slint GUI + CLI entry points a file manager can call.
//!
//!   warchiver open <archive>
//!   warchiver extract-here [--single-folder] <archives...>
//!   warchiver extract-to <dest> <archives...>
//!   warchiver compress-to <archive> <paths...> [--encrypt] [--format zst|gz|xz|bz2|zip|7z|tar]
//!   warchiver list|test <archive>                (headless helpers)
//!
//! `--headless` runs jobs in the terminal without opening a window.

mod cli;
mod gui;

fn main() {
    std::process::exit(cli::run());
}
