//! Kargo CLI binary: parse the invocation, settle output and logging, dispatch.

mod cli;
mod commands;
mod signals;

/// Windows hands the main thread 1 MiB; resolution recurses with graph depth.
const STACK: usize = 16 * 1024 * 1024;

fn main() {
    let worker = std::thread::Builder::new()
        .name("kargo".to_string())
        .stack_size(STACK)
        .spawn(run)
        .expect("the worker thread can be spawned");

    if let Err(panic) = worker.join() {
        std::panic::resume_unwind(panic);
    }
}

fn run() {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(STACK)
        .build()
        .expect("the async runtime can be built")
        .block_on(start());
}

async fn start() {
    // Parsed before logging is set up because `--color` governs both.
    let args = cli::parse();

    kargo_util::ui::init(args.verbosity(), args.color.into());
    install_error_handler();

    tracing_subscriber::fmt()
        // Diagnostics belong on stderr; stdout carries only pipeable output.
        .with_writer(std::io::stderr)
        .with_ansi(console::colors_enabled_stderr())
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    // Reported here rather than returned, so the exit status can say which.
    if let Err(report) = commands::dispatch(args).await {
        // `Debug` is miette's rendering entry point, handler and all.
        kargo_util::ui::diagnostic(format!("{report:?}").trim_end());
        std::process::exit(kargo_util::errors::status_of(&report));
    }
}

// miette decides colour for itself, so an error would stay coloured under
// `--color never`. Runs after `ui::init`, which settles the question.
fn install_error_handler() {
    let color = console::colors_enabled_stderr();
    let unicode = console::Term::stderr().features().wants_emoji();

    // Fails only if a hook is already set, which cannot happen here.
    let _ = miette::set_hook(Box::new(move |_| {
        Box::new(miette::MietteHandlerOpts::new().color(color).unicode(unicode).build())
    }));
}
