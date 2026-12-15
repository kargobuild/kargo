//! Kargo CLI binary.
//!
//! This is the entry point for the `kargo` command-line tool. It parses
//! arguments with `clap`, applies the invocation's output settings, initializes
//! logging via `tracing`, and dispatches to the appropriate command handler.

mod cli;
mod commands;
mod signals;

#[tokio::main]
async fn main() {
    // Parsed before logging is set up because `--color` governs both.
    let args = cli::parse();

    kargo_util::ui::init(args.verbosity(), args.color.into());
    install_error_handler();

    tracing_subscriber::fmt()
        // Logs are diagnostics, so they belong on stderr with the rest of the
        // status output; stdout carries only pipeable command output.
        .with_writer(std::io::stderr)
        .with_ansi(console::colors_enabled_stderr())
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    // The error is reported here rather than by returning it from `main`, so
    // that the exit status can say what kind of failure it was.
    if let Err(report) = commands::dispatch(args).await {
        // `Debug` is miette's rendering entry point: it prints the message,
        // the diagnostic code, and the help line through the installed handler.
        kargo_util::ui::diagnostic(format!("{report:?}").trim_end());
        std::process::exit(kargo_util::errors::status_of(&report));
    }
}

// miette decides colour and box-drawing for itself, so without this an error
// stays coloured under `--color never` while every other line obeys the flag.
// Must run after `kargo_util::ui::init`, which settles the colour question.
fn install_error_handler() {
    let color = console::colors_enabled_stderr();
    let unicode = console::Term::stderr().features().wants_emoji();

    // Fails only if a hook is already set, which cannot happen here.
    let _ = miette::set_hook(Box::new(move |_| {
        Box::new(miette::MietteHandlerOpts::new().color(color).unicode(unicode).build())
    }));
}
