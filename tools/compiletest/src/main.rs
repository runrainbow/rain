//! `compiletest [TESTS_DIR]`: runs the suites and prints a report.
//! Exits 0 when every test passes, 1 otherwise.

use clap::Parser;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

/// Run Rain's test suites.
#[derive(Parser)]
#[command(name = "compiletest")]
struct Args {
    /// Tests root with run-pass/, compile-fail/ and dev-vs-release/.
    #[arg(default_value = "tests")]
    root: PathBuf,
    /// The rain binary. Defaults to `rain` next to this executable.
    #[arg(long)]
    rain: Option<PathBuf>,
    /// Only run tests whose path contains this.
    #[arg(long)]
    filter: Option<String>,
    /// Also run run-pass tests as release builds (`rain run --release`).
    #[arg(long)]
    release: bool,
    /// Build release runs with AddressSanitizer and fail on leaks (implies --release).
    #[arg(long)]
    sanitize: bool,
    /// Run only the run-pass tests, as programs for this target (such as
    /// x86_64-pc-windows-gnu, through $RAIN_WINDOWS_RUNNER), skipping those
    /// it can't run.
    #[arg(long, conflicts_with_all = ["release", "sanitize"])]
    target: Option<String>,
    /// Print the report as JSON.
    #[arg(long)]
    json: bool,
    /// Parallel jobs (default: one per CPU).
    #[arg(long)]
    jobs: Option<usize>,
    /// Default per-command timeout in seconds.
    #[arg(long, default_value_t = 20)]
    timeout: u64,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let rain = args.rain.unwrap_or_else(|| {
        let exe = std::env::current_exe().expect("current exe");
        exe.with_file_name(format!("rain{}", std::env::consts::EXE_SUFFIX))
    });
    if !rain.is_file() {
        eprintln!(
            "compiletest: no rain binary at {}; build it with `cargo build -p rain_driver` or pass --rain",
            rain.display()
        );
        return ExitCode::from(2);
    }
    let mut config = compiletest::Config::new(rain.clone(), args.root);
    // Never the shared cache unless asked: a cache next to the binaries
    // (`target/tmp/rain-cache`, the one `cargo test` uses).
    if std::env::var_os("RAIN_CACHE_DIR").is_none()
        && let Some(target) = rain.parent().and_then(|d| d.parent())
    {
        let cache = target.join("tmp").join("rain-cache");
        config.env.push((
            "RAIN_CACHE_DIR".into(),
            cache.to_string_lossy().into_owned(),
        ));
    }
    config.filter = args.filter;
    config.release = args.release || args.sanitize;
    config.sanitize = args.sanitize;
    if args.target.is_some() {
        config.suites = vec![compiletest::Suite::RunPass];
    }
    config.target = args.target;
    config.timeout = Duration::from_secs(args.timeout);
    if let Some(j) = args.jobs {
        config.jobs = j;
    }
    let report = compiletest::run(&config);
    if args.json {
        println!("{}", report.json());
    } else {
        print!("{}", report.human());
    }
    if report.failed() == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
