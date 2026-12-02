//! `flash-copy`: headless front-end to flash-core (benchmarks, scripting).

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use flash_core::{
    ConflictResolution, Control, CopyOptions, DataStrategy, ErrorAction, Flush, Operation, Phase,
    Policy, Progress,
};

const USAGE: &str = "\
usage: flash-copy [options] SOURCE... DEST_DIR

  --move                    move instead of copy
  --workers N               worker threads (default: from devices)
  --no-reflink              never try FICLONE
  --read-write              force pread/pwrite (no copy_file_range)
  --flush none|write-behind|durable   (default: write-behind)
  --window MIB              write-behind window per worker (default: 64)
  --on-conflict keep-both|skip|replace (default: keep-both)
  --on-error skip|abort     (default: skip)
  --no-xattrs               do not copy extended attributes
  --preallocate             fallocate large destination files up front
  --limit MIB               bandwidth limit in MiB/s
  --progress                print progress to stderr
";

struct Args {
    sources: Vec<PathBuf>,
    dest: PathBuf,
    opts: CopyOptions,
    policy: Policy,
    progress: bool,
}

fn value<'a>(it: &mut impl Iterator<Item = &'a String>, flag: &str) -> Result<&'a String, String> {
    it.next().ok_or_else(|| format!("{flag} needs a value"))
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut opts = CopyOptions::default();
    let mut policy = Policy::default();
    let mut flush = "write-behind".to_owned();
    let mut window = Flush::DEFAULT_WINDOW;
    let mut progress = false;
    let mut paths = Vec::new();
    let mut it = argv.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--move" => opts.operation = Operation::Move,
            "--workers" => {
                let n: usize = value(&mut it, arg)?
                    .parse()
                    .map_err(|e| format!("--workers: {e}"))?;
                opts.workers = Some(NonZeroUsize::new(n).ok_or("--workers must be > 0")?);
            }
            "--no-reflink" => opts.reflink = false,
            "--read-write" => opts.strategy = DataStrategy::ReadWrite,
            "--flush" => value(&mut it, arg)?.clone_into(&mut flush),
            "--window" => {
                let mib: u64 = value(&mut it, arg)?
                    .parse()
                    .map_err(|e| format!("--window: {e}"))?;
                window = mib.checked_mul(1024 * 1024).ok_or("--window too large")?;
            }
            "--on-conflict" => {
                policy.conflict = match value(&mut it, arg)?.as_str() {
                    "keep-both" => ConflictResolution::KeepBoth,
                    "skip" => ConflictResolution::Skip,
                    "replace" => ConflictResolution::Replace,
                    other => return Err(format!("--on-conflict: unknown value {other}")),
                }
            }
            "--on-error" => {
                policy.error = match value(&mut it, arg)?.as_str() {
                    "skip" => ErrorAction::Skip,
                    "abort" => ErrorAction::Abort,
                    other => return Err(format!("--on-error: unknown value {other}")),
                }
            }
            "--no-xattrs" => opts.preserve_xattrs = false,
            "--preallocate" => opts.preallocate = true,
            "--limit" => {
                let mib: u64 = value(&mut it, arg)?
                    .parse()
                    .map_err(|e| format!("--limit: {e}"))?;
                let bps = mib
                    .checked_mul(1024 * 1024)
                    .and_then(std::num::NonZeroU64::new);
                opts.bandwidth_limit = Some(bps.ok_or("--limit must be > 0")?);
            }
            "--progress" => progress = true,
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            path => paths.push(PathBuf::from(path)),
        }
    }
    opts.flush = match flush.as_str() {
        "none" => Flush::None,
        "write-behind" => Flush::WriteBehind { window },
        "durable" => Flush::Durable { window },
        other => return Err(format!("--flush: unknown value {other}")),
    };
    let dest = paths.pop().ok_or("missing DEST_DIR")?;
    if paths.is_empty() {
        return Err("missing SOURCE".to_owned());
    }
    Ok(Args {
        sources: paths,
        dest,
        opts,
        policy,
        progress,
    })
}

#[allow(clippy::cast_precision_loss)]
fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn spawn_progress_printer(progress: Arc<Progress>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut last = 0u64;
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let s = progress.snapshot();
            let rate = mib(s.bytes_done.saturating_sub(last)) * 2.0;
            last = s.bytes_done;
            eprintln!(
                "{:5.1}%  {:>9.1}/{:.1} MiB  {}/{} files  {:7.1} MiB/s  {:?}",
                s.fraction() * 100.0,
                mib(s.bytes_done),
                mib(s.total_bytes),
                s.files_done,
                s.total_files,
                rate,
                s.phase
            );
            if s.phase == Phase::Done {
                break;
            }
        }
    })
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("FLASH_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse(&raw_args) {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("flash-copy: {msg}");
            }
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    let progress = Arc::new(Progress::new());
    let control = Control::new();
    let printer = args
        .progress
        .then(|| spawn_progress_printer(progress.clone()));
    let result = flash_core::run(
        &args.sources,
        &args.dest,
        &args.opts,
        &progress,
        &control,
        &args.policy,
    );
    if let Some(p) = printer {
        if p.join().is_err() {
            eprintln!("flash-copy: progress printer panicked");
        }
    }

    match result {
        Ok(report) => {
            let secs = report.elapsed.as_secs_f64().max(1e-9);
            eprintln!(
                "copied {} files ({:.1} MiB) + {} links, renamed {}, skipped {} in {:.3}s ({:.1} MiB/s), {} workers, methods {:?}",
                report.files_copied,
                mib(report.bytes_copied),
                report.links_copied,
                report.renamed,
                report.entries_skipped,
                secs,
                mib(report.bytes_copied) / secs,
                report.workers,
                report.methods,
            );
            for w in &report.warnings {
                eprintln!("warning: {w}");
            }
            for e in &report.errors {
                eprintln!("error: {e}");
            }
            if report.is_clean() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("flash-copy: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Args, String> {
        parse(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
    }

    #[test]
    fn defaults() {
        let a = args("a b dst").unwrap();
        assert_eq!(a.sources, [PathBuf::from("a"), PathBuf::from("b")]);
        assert_eq!(a.dest, PathBuf::from("dst"));
        assert_eq!(a.opts, CopyOptions::default());
    }

    #[test]
    fn flags() {
        let a = args(
            "--move --workers 3 --read-write --flush durable --window 8 --on-conflict skip s d",
        )
        .unwrap();
        assert_eq!(a.opts.operation, Operation::Move);
        assert_eq!(a.opts.workers.map(NonZeroUsize::get), Some(3));
        assert_eq!(a.opts.strategy, DataStrategy::ReadWrite);
        assert_eq!(
            a.opts.flush,
            Flush::Durable {
                window: 8 * 1024 * 1024
            }
        );
        assert_eq!(a.policy.conflict, ConflictResolution::Skip);
    }

    #[test]
    fn errors() {
        assert!(args("only-dest").is_err());
        assert!(args("--workers 0 a b").is_err());
        assert!(args("--flush sometimes a b").is_err());
        assert!(args("--bogus a b").is_err());
        assert!(args("--workers").is_err());
    }
}
