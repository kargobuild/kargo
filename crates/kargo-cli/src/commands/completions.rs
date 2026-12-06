use clap::CommandFactory;
use clap_complete::Shell;
use miette::Result;

use kargo_ops::ops_completions::{self, Location};
use kargo_util::errors::KargoError;
use kargo_util::ui;

use crate::cli::Cli;

// Walking the command tree takes up to 1 MiB, which overflowed the main
// thread's own 1 MiB on x86_64-pc-windows-msvc. Reserved, not committed.
const RENDER_STACK: usize = 8 * 1024 * 1024;

pub fn exec(shell: Shell, install: bool) -> Result<()> {
    let script = generate(shell)?;

    if !install {
        emit(&script);
        return Ok(());
    }

    report(&ops_completions::install(&shell.to_string(), &script)?);
    Ok(())
}

fn generate(shell: Shell) -> Result<String> {
    let worker = std::thread::Builder::new()
        .stack_size(RENDER_STACK)
        .spawn(move || render(shell))
        .map_err(KargoError::Io)?;

    // Resumed so the thread does not swallow the report.
    Ok(worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
}

fn render(shell: Shell) -> String {
    let mut command = Cli::command();
    let name = command.get_name().to_string();

    let mut script = Vec::new();
    clap_complete::generate(shell, &mut command, name, &mut script);

    // The generators write UTF-8, so the lossy conversion never substitutes.
    String::from_utf8_lossy(&script).into_owned()
}

fn emit(script: &str) {
    for line in script.lines() {
        ui::data(line);
    }
}

fn report(location: &Location) {
    ui::status_success("Installed", &format!("completions to {}", location.path.display()));

    if let Some(activation) = &location.activation {
        ui::note(&format!("add this line to {}:", activation.rc_file));
        ui::note(&format!("  {}", activation.line));
    }
}
