use crate::gui::{self, Startup};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};
use warchiver_core::batch::{self, BatchMode, Job};
use warchiver_core::create::{create, CreateOptions};
use warchiver_core::extract::{verify, ExtractOptions, OverwritePolicy};
use warchiver_core::util::human_size;
use warchiver_core::{list, ArchiveFormat, CancelToken, Error, Limits, ListOptions, Progress, ProgressSink};

#[derive(Parser)]
#[command(name = "warchiver", version, about = "Safe, fast archive manager")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Clone, Copy, ValueEnum)]
enum OverwriteArg {
    Rename,
    Skip,
    Overwrite,
    Error,
}

#[derive(Args, Clone)]
struct ExtractArgs {
    /// Put every archive into the destination itself instead of one folder per archive
    #[arg(long)]
    single_folder: bool,
    /// Run in the terminal, no window
    #[arg(long)]
    headless: bool,
    #[arg(long, value_enum, default_value = "rename")]
    overwrite: OverwriteArg,
    /// Recreate symlinks that stay inside the destination (default: skip them)
    #[arg(long)]
    symlinks: bool,
    #[arg(long, env = "WARCHIVER_PASSWORD", hide_env_values = true)]
    password: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open an archive in the browser window
    Open { path: PathBuf },
    /// Extract next to the archive(s)
    ExtractHere {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[command(flatten)]
        args: ExtractArgs,
    },
    /// Extract into a chosen directory
    ExtractTo {
        dest: PathBuf,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[command(flatten)]
        args: ExtractArgs,
    },
    /// Create an archive from files / folders
    CompressTo {
        archive: PathBuf,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// zst | gz | xz | bz2 | zip | 7z | tar (default: guessed from the archive name)
        #[arg(long)]
        format: Option<String>,
        #[arg(long)]
        level: Option<u32>,
        #[arg(long)]
        no_hidden: bool,
        /// Encrypt ZIP or 7z with AES-256 (prompt or WARCHIVER_PASSWORD)
        #[arg(long)]
        encrypt: bool,
        #[arg(long)]
        headless: bool,
    },
    /// Print archive contents
    List { path: PathBuf },
    /// Verify an archive without writing anything
    Test { path: PathBuf },
}

pub fn format_from_name(name: &str) -> Option<ArchiveFormat> {
    let n = name.to_ascii_lowercase();
    let t = |s: &[&str]| s.iter().any(|e| n.ends_with(e));
    Some(if t(&[".tar.zst", ".tzst"]) { ArchiveFormat::TarZst }
        else if t(&[".tar.gz", ".tgz"]) { ArchiveFormat::TarGz }
        else if t(&[".tar.xz", ".txz"]) { ArchiveFormat::TarXz }
        else if t(&[".tar.bz2", ".tbz2"]) { ArchiveFormat::TarBz2 }
        else if t(&[".7z"]) { ArchiveFormat::SevenZ }
        else if t(&[".zip"]) { ArchiveFormat::Zip }
        else if t(&[".tar"]) { ArchiveFormat::Tar }
        else { return None })
}

fn format_from_flag(s: &str) -> Option<ArchiveFormat> {
    match s.to_ascii_lowercase().trim_start_matches("tar.") {
        "zst" | "zstd" => Some(ArchiveFormat::TarZst),
        "gz" | "gzip" => Some(ArchiveFormat::TarGz),
        "xz" => Some(ArchiveFormat::TarXz),
        "bz2" | "bzip2" => Some(ArchiveFormat::TarBz2),
        "7z" => Some(ArchiveFormat::SevenZ),
        "zip" => Some(ArchiveFormat::Zip),
        "tar" => Some(ArchiveFormat::Tar),
        _ => None,
    }
}

fn extract_opts(a: &ExtractArgs) -> ExtractOptions {
    ExtractOptions {
        overwrite: match a.overwrite {
            OverwriteArg::Rename => OverwritePolicy::Rename,
            OverwriteArg::Skip => OverwritePolicy::Skip,
            OverwriteArg::Overwrite => OverwritePolicy::Overwrite,
            OverwriteArg::Error => OverwritePolicy::Error,
        },
        symlinks: if a.symlinks { warchiver_core::SymlinkPolicy::WithinRoot } else { warchiver_core::SymlinkPolicy::Skip },
        password: a.password.clone(),
        ..ExtractOptions::default()
    }
}

struct TermSink;
impl ProgressSink for TermSink {
    fn report(&self, p: &Progress) {
        let pct = p.fraction().map(|f| format!("{:5.1}%", f * 100.0)).unwrap_or_else(|| "  ...".into());
        eprint!("\r\x1b[2K{pct} {:>10}/s  {}", human_size(p.bytes_per_sec as u64), p.current);
    }
}

fn plan_here(paths: &[PathBuf], single: bool) -> Result<(Vec<Job>, BatchMode), Error> {
    let dest = paths
        .first()
        .and_then(|p| p.parent())
        .map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p })
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let mode = if single { BatchMode::SingleFolder } else { BatchMode::SeparateFolders };
    Ok((batch::plan(paths, &dest, mode)?, mode))
}

fn run_jobs_headless(jobs: Vec<Job>, opts: ExtractOptions) -> i32 {
    let results = batch::run(&jobs, &opts, &TermSink, &CancelToken::new());
    eprintln!();
    let mut code = 0;
    for (job, r) in results {
        match r {
            Ok(s) => {
                println!("ok   {} -> {} ({} files, {})", job.archive.display(), s.dest.display(), s.files, human_size(s.bytes));
                for sk in s.skipped {
                    eprintln!("warn skipped {:?}: {}", sk.entry, sk.reason);
                }
            }
            Err(e) => {
                eprintln!("FAIL {}: {e}", job.archive.display());
                code = 1;
            }
        }
    }
    code
}

pub fn run() -> i32 {
    let cli = Cli::parse();
    let res: Result<i32, Error> = (|| {
        Ok(match cli.cmd {
            None => gui::run(Startup::Nothing),
            Some(Cmd::Open { path }) => gui::run(Startup::Open(path)),
            Some(Cmd::ExtractHere { paths, args }) => {
                let (jobs, _) = plan_here(&paths, args.single_folder)?;
                let opts = extract_opts(&args);
                if args.headless { run_jobs_headless(jobs, opts) } else { gui::run(Startup::Extract(jobs, Box::new(opts))) }
            }
            Some(Cmd::ExtractTo { dest, paths, args }) => {
                let mode = if args.single_folder { BatchMode::SingleFolder } else { BatchMode::SeparateFolders };
                let jobs = batch::plan(&paths, &dest, mode)?;
                let opts = extract_opts(&args);
                if args.headless { run_jobs_headless(jobs, opts) } else { gui::run(Startup::Extract(jobs, Box::new(opts))) }
            }
            Some(Cmd::CompressTo { archive, paths, format, level, no_hidden, encrypt, headless }) => {
                let fmt = match format.as_deref() {
                    Some(f) => format_from_flag(f).ok_or_else(|| Error::InvalidInput(format!("unknown format {f:?}")))?,
                    None => format_from_name(&archive.to_string_lossy()).unwrap_or(ArchiveFormat::TarZst),
                };
                let password = if encrypt {
                    if !matches!(fmt, ArchiveFormat::Zip | ArchiveFormat::SevenZ) {
                        return Err(Error::Unsupported("encryption requires ZIP or 7z".into()));
                    }
                    Some(match std::env::var("WARCHIVER_PASSWORD") {
                        Ok(pw) => pw,
                        Err(std::env::VarError::NotUnicode(_)) => return Err(Error::InvalidInput("password must be UTF-8".into())),
                        Err(std::env::VarError::NotPresent) => {
                            let prompt = |label| rpassword::prompt_password(label)
                                .map_err(|e| Error::io("read password from terminal", e));
                            let pw = prompt("Password: ")?;
                            if pw != prompt("Confirm password: ")? {
                                return Err(Error::InvalidInput("passwords do not match".into()));
                            }
                            pw
                        }
                    })
                } else { None };
                let opts = CreateOptions { format: fmt, level, password, include_hidden: !no_hidden, ..CreateOptions::default() };
                if headless {
                    let s = create(&archive, &paths, &opts, &TermSink, &CancelToken::new())?;
                    eprintln!();
                    println!("created {} ({} files, {})", archive.display(), s.files, human_size(s.bytes));
                    0
                } else {
                    gui::run(Startup::Compress { output: archive, inputs: paths, opts: Box::new(opts) })
                }
            }
            Some(Cmd::List { path }) => {
                let opts = ListOptions { password: std::env::var("WARCHIVER_PASSWORD").ok(), ..Default::default() };
                for e in list(&path, &opts, &CancelToken::new())? {
                    println!("{:>12}  {}  {}{}", e.size.map(|s| s.to_string()).unwrap_or_else(|| "?".into()),
                        e.modified.map(warchiver_core::util::format_unix).unwrap_or_else(|| "-".repeat(16)),
                        e.path, if warchiver_core::safety::is_path_safe(&e.path) { "" } else { "   [UNSAFE PATH]" });
                }
                0
            }
            Some(Cmd::Test { path }) => {
                let s = verify(&path, std::env::var("WARCHIVER_PASSWORD").ok().as_deref(), &Limits::default(), &TermSink, &CancelToken::new())?;
                eprintln!();
                println!("OK: {} files, {} verified", s.files, human_size(s.bytes));
                0
            }
        })
    })();
    match res {
        Ok(c) => c,
        Err(e) => {
            eprintln!("warchiver: {e}");
            1
        }
    }
}
