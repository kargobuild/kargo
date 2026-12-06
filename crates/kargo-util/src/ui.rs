//! Kargo's terminal output surface.
//!
//! Every user-facing line Kargo prints goes through this module, so that
//! verbosity, colour, and glyph fallback are decided in one place instead of
//! at each call site.
//!
//! Status lines, progress indicators, and diagnostics go to stderr. [`data`]
//! writes to stdout, which is reserved for output a caller may pipe into
//! another program: dependency trees, cache sizes, version listings.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use console::{Emoji, Style};
use indicatif::{ProgressBar, ProgressStyle};

// Matches Cargo's label column, so the two tools' output reads the same way for
// a developer alternating between them.
const LABEL_WIDTH: usize = 12;

// The glyph margin left of the label. Lines without a glyph pad it out, so
// labels stay right-aligned on the same column whether or not the line carries
// a symbol.
const GLYPH_WIDTH: usize = 2;

// Each glyph carries the ASCII it degrades to; `resolve_glyph` decides when
// that happens.
const CHECK: Emoji<'static, 'static> = Emoji("✓", "+");
const CROSS: Emoji<'static, 'static> = Emoji("✗", "x");
const ALERT: Emoji<'static, 'static> = Emoji("⚠", "!");

/// How much Kargo prints, set from the CLI's `-q` and `-v` flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Verbosity {
    /// Warnings and errors only.
    Quiet,
    /// Status lines, warnings, and errors.
    #[default]
    Normal,
    /// Everything, including per-step detail.
    Verbose,
}

/// Whether to emit ANSI colour, mirroring the `--color` flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorChoice {
    /// Let the terminal and environment decide.
    #[default]
    Auto,
    /// Always colour, even when piped.
    Always,
    /// Never colour.
    Never,
}

// Importance of a line, which `visible` turns into a decision for a given
// `Verbosity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Important,
    Normal,
    Detail,
}

static VERBOSITY: OnceLock<Verbosity> = OnceLock::new();

static PENDING_CLEAR: AtomicBool = AtomicBool::new(false);

/// Apply the invocation's verbosity and colour choices process-wide.
///
/// Called once from `main`. A second call is ignored rather than honoured:
/// the mode belongs to the invocation, and letting a library change it mid-run
/// would make output depend on call order.
pub fn init(verbosity: Verbosity, color: ColorChoice) {
    let _ = VERBOSITY.set(verbosity);

    match color {
        // `console` already resolves this from TTY detection plus NO_COLOR,
        // CLICOLOR, and CLICOLOR_FORCE, so Auto means "do not interfere".
        ColorChoice::Auto => {}
        ColorChoice::Always => set_colors(true),
        ColorChoice::Never => set_colors(false),
    }
}

fn set_colors(on: bool) {
    console::set_colors_enabled(on);
    console::set_colors_enabled_stderr(on);
}

/// The verbosity set by [`init`], or [`Verbosity::Normal`] if unset.
pub fn verbosity() -> Verbosity {
    VERBOSITY.get().copied().unwrap_or_default()
}

/// Clear the terminal before the next line Kargo writes, instead of now.
///
/// `kargo watch` wipes the screen on each cycle so a rebuild reads from the
/// top. Clearing the moment a change is detected takes the previous cycle's
/// diagnostics with it and then leaves an empty screen for as long as the
/// build takes, so the request waits for the line that replaces them. Nothing
/// printed means nothing cleared.
///
/// The clear is dropped rather than performed when stderr is not a terminal,
/// which is what keeps the escape sequence out of a piped log.
pub fn clear_before_next_line() {
    PENDING_CLEAR.store(true, Ordering::Relaxed);
}

// One writer at a time. A concurrent build has several compilations reporting
// at once, and a deferred clear has to happen immediately before the line that
// replaces what it wiped: unserialised, another unit's output can land in
// between and be erased by a clear it did not ask for.
static STREAM: Mutex<()> = Mutex::new(());

// Every line Kargo writes to stderr goes through here, past the point where the
// caller has decided it is going to write: a line suppressed by `-q` must leave
// the clear request standing for the next line that is not.
//
// A poisoned lock is taken as it is. Output is not worth failing a command
// over, and the writes it guards are each one `writeln!`, so the stream is
// never left half a line.
fn to_stderr(write: impl FnOnce(&mut dyn Write)) {
    let _stream = STREAM.lock().unwrap_or_else(PoisonError::into_inner);
    clear_if_pending();
    write(&mut std::io::stderr());
}

fn clear_if_pending() {
    let stderr = console::Term::stderr();
    if clears_screen(take(&PENDING_CLEAR), stderr.is_term()) {
        let _ = stderr.clear_screen();
    }
}

// `console` writes the escape sequence to whatever stderr is, so a redirected
// stream has to be excluded here or every cycle leaves `\x1b[2J` in the log.
fn clears_screen(pending: bool, is_term: bool) -> bool {
    pending && is_term
}

// Takes the flag as an argument rather than reading the static, so the
// consume-once rule is testable without the global. A request is taken even
// when it cannot be performed: one that outlived its cycle would fire at an
// unrelated moment later.
fn take(flag: &AtomicBool) -> bool {
    flag.swap(false, Ordering::Relaxed)
}

fn visible(level: Level, verbosity: Verbosity) -> bool {
    match level {
        Level::Important => true,
        Level::Normal => verbosity != Verbosity::Quiet,
        Level::Detail => verbosity == Verbosity::Verbose,
    }
}

fn continuation_indent() -> usize {
    GLYPH_WIDTH + LABEL_WIDTH + 1
}

// Not `Emoji`'s own `Display`: that consults the locale alone, so it answers
// yes for a piped stream on macOS and on any UTF-8 Linux. Asking the terminal
// for its features instead also requires stderr to be a terminal, so a
// redirected stream gets ASCII and CI logs stay readable.
fn resolve_glyph(symbol: Emoji<'static, 'static>) -> &'static str {
    static WANTS_GLYPHS: OnceLock<bool> = OnceLock::new();

    let wants = *WANTS_GLYPHS.get_or_init(|| console::Term::stderr().features().wants_emoji());
    if wants {
        symbol.0
    } else {
        symbol.1
    }
}

fn render(glyph: &str, label: &str, message: &str, style: &Style) -> String {
    // Padding is computed on unstyled text and the result styled as a whole,
    // so column alignment never depends on whether colour is on.
    let prefix = format!("{glyph:<gw$}{label:>lw$}", gw = GLYPH_WIDTH, lw = LABEL_WIDTH);
    let line = format!("{} {message}", style.apply_to(prefix));
    line.trim_end().to_string()
}

fn emit(level: Level, glyph: &str, label: &str, message: &str, style: &Style) {
    if !visible(level, verbosity()) {
        return;
    }
    let line = render(glyph, label, message, style);
    to_stderr(|out| drop(writeln!(out, "{line}")));
}

fn action_style() -> Style {
    Style::new().green().bold().for_stderr()
}

/// How long a command took, in the form a closing line reports it: `1.23s`.
///
/// One place rather than a `{:.2}s` at each site: every command that reports a
/// duration reports it to the same precision, so a developer comparing two
/// runs is comparing the same number.
pub fn elapsed(duration: std::time::Duration) -> String {
    format!("{:.2}s", duration.as_secs_f64())
}

/// Print an action status line: `   Compiling my-app v0.1.0`.
pub fn status(label: &str, message: &str) {
    emit(Level::Normal, "", label, message, &action_style());
}

/// Like [`status`], for informational lines that report no action.
pub fn status_info(label: &str, message: &str) {
    emit(
        Level::Normal,
        "",
        label,
        message,
        &Style::new().cyan().bold().for_stderr(),
    );
}

/// Print a terminal success line, marked with a check glyph.
///
/// Reserved for the last line of a command. Intermediate steps use [`status`]:
/// a glyph on every line stops carrying information.
pub fn status_success(label: &str, message: &str) {
    emit(Level::Normal, resolve_glyph(CHECK), label, message, &action_style());
}

/// Print a warning, marked with an alert glyph. Shown even when quiet.
pub fn status_warn(label: &str, message: &str) {
    emit(
        Level::Important,
        resolve_glyph(ALERT),
        label,
        message,
        &Style::new().yellow().bold().for_stderr(),
    );
}

/// Print a failure, marked with a cross glyph. Shown even when quiet.
pub fn status_error(label: &str, message: &str) {
    emit(
        Level::Important,
        resolve_glyph(CROSS),
        label,
        message,
        &Style::new().red().bold().for_stderr(),
    );
}

fn continuation(level: Level, message: &str) {
    if !visible(level, verbosity()) {
        return;
    }
    let styled = Style::new().dim().for_stderr().apply_to(message).to_string();
    let indent = continuation_indent();
    to_stderr(|out| drop(writeln!(out, "{:indent$}{styled}", "")));
}

/// Print a continuation line under the preceding status line.
pub fn note(message: &str) {
    continuation(Level::Normal, message);
}

/// Print a blank separator line, to group a command's phases.
pub fn blank() {
    if !visible(Level::Normal, verbosity()) {
        return;
    }
    to_stderr(|out| drop(writeln!(out)));
}

/// Like [`note`], but shown only under `-v`.
pub fn detail(message: &str) {
    continuation(Level::Detail, message);
}

/// Write a line to stdout.
///
/// Reserved for output a caller may pipe elsewhere. Never suppressed by `-q`:
/// running the command is itself the request for this output.
pub fn data(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// Print a compiler diagnostic verbatim.
///
/// Kept in the compiler's own `file:line:col: severity: message` shape, which
/// editors and CI annotators parse and the label column would break. Shown
/// even when quiet: a diagnostic is the reason the command was run.
pub fn diagnostic(line: &str) {
    to_stderr(|out| drop(writeln!(out, "{line}")));
}

/// Print one unit's diagnostics as a single block.
///
/// Several compilations run at once, and each reports its own: written a line
/// at a time, one unit's diagnostics arrive split by another's.
pub fn diagnostics(lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let block = lines.join("\n");
    to_stderr(|out| drop(writeln!(out, "{block}")));
}

/// Relay a child process's captured stdout verbatim, without a trailing
/// newline of our own.
///
/// Neither formatted nor gated on verbosity: this is a child process's own
/// output, and `kargo test` exists to show it.
///
/// For a child that may not exit on its own, relaying is the wrong shape --
/// nothing appears until it does. Those processes inherit Kargo's streams
/// instead; see `kargo_util::process::CommandBuilder::spawn`.
pub fn relay_stdout(text: &str) {
    let _ = write!(std::io::stdout(), "{text}");
}

/// Relay a child process's captured stderr verbatim. See [`relay_stdout`].
pub fn relay_stderr(text: &str) {
    to_stderr(|out| drop(write!(out, "{text}")));
}

/// Compile a progress template into a style, falling back to the default.
///
/// Every caller passes a literal, so the parse cannot fail in practice. The
/// fallback is silent rather than a `Result` because a progress bar is
/// decoration: losing its layout is not worth failing a command over, and a
/// panic here certainly is not.
pub fn progress_style(template: &str) -> ProgressStyle {
    ProgressStyle::default_bar()
        .template(template)
        .unwrap_or_else(|_| ProgressStyle::default_bar())
}

/// Create an animated spinner for indeterminate progress.
///
/// The spinner ticks automatically and should be finished with
/// [`ProgressBar::finish_with_message`] or [`ProgressBar::finish_and_clear`].
/// Returns a hidden bar when quiet, so callers need no special case.
pub fn spinner(message: &str) -> ProgressBar {
    if verbosity() == Verbosity::Quiet {
        return ProgressBar::hidden();
    }

    // Nothing is written here: the bar draws itself. The clear still has to be
    // consumed, and under the same lock as every other write.
    to_stderr(|_| {});
    let pb = ProgressBar::new_spinner();
    pb.set_style(progress_style("{spinner:.green} {msg}"));
    pb.set_message(message.to_string());
    pb.enable_steady_tick(std::time::Duration::from_millis(80));
    pb
}

/// Run `work` with a spinner on the stream, cleared before returning.
///
/// The spinner has to be gone before the caller prints anything: a compiler
/// diagnostic written while the steady tick is still running interleaves with
/// it. Taking the work as a closure is what guarantees that — a `?` applied to
/// the call inside would otherwise leave the spinner ticking underneath the
/// error report.
///
/// A spinner rather than a [`progress_bar`] because the work it covers is one
/// opaque subprocess: there is no position to report, and a bar stuck at `0/n`
/// reads more like a hang than silence does.
pub fn while_spinning<T>(message: &str, work: impl FnOnce() -> T) -> T {
    let spinner = spinner(message);
    let outcome = work();
    spinner.finish_and_clear();
    outcome
}

/// Create a progress bar of known length for determinate progress.
///
/// Returns a hidden bar when quiet, so callers need no special case.
pub fn progress_bar(len: u64, message: &str) -> ProgressBar {
    if verbosity() == Verbosity::Quiet {
        return ProgressBar::hidden();
    }

    to_stderr(|_| {});
    let pb = ProgressBar::new(len);
    pb.set_style(progress_style("{msg} [{bar:40.cyan/blue}] {pos}/{len} ({eta})").progress_chars("=> "));
    pb.set_message(message.to_string());
    pb
}

// `render` and the verbosity gate are private, and they are the two pieces
// most likely to regress, so these tests live here rather than under tests/.
// An unstyled `Style` emits no escape codes, which keeps expected strings
// readable and independent of whether the test runner is a terminal.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn while_spinning_returns_what_the_work_returned_and_leaves_no_bar_behind() {
        let spun = while_spinning("Type-checking 3 source file(s)...", || {
            Err::<(), &str>("the compiler failed")
        });

        assert_eq!(
            spun,
            Err("the compiler failed"),
            "the outcome has to pass through untouched: the caller applies `?` to it, and the \
             spinner is cleared first precisely so the error report is not written under a \
             ticking bar"
        );
    }

    #[test]
    fn a_deferred_clear_is_taken_once() {
        let pending = AtomicBool::new(true);

        assert!(take(&pending), "the first line after the request clears the screen");
        assert!(
            !take(&pending),
            "and every line after it does not: `kargo watch` asks once per cycle, and a clear \
             that repeated would wipe the build output it was waiting for"
        );
    }

    #[test]
    fn a_clear_reaches_the_stream_only_when_it_is_a_terminal() {
        assert!(clears_screen(true, true));
        assert!(
            !clears_screen(true, false),
            "the escape sequence would land in the log instead, which is what `kargo watch` \
             once wrote per cycle into piped output"
        );
        assert!(!clears_screen(false, true), "nothing was asked for");
    }

    #[test]
    fn a_clear_asked_for_with_no_terminal_is_dropped_and_not_left_standing() {
        clear_before_next_line();

        clear_if_pending();

        assert!(
            !PENDING_CLEAR.load(Ordering::Relaxed),
            "the test runner's stderr is not a terminal, so the request is taken and discarded:              one left standing would clear the screen at an unrelated moment later"
        );
    }

    #[test]
    fn status_line_puts_label_in_a_fixed_column() {
        let line = render("", "Compiling", "my-app v0.1.0", &Style::new());
        assert_eq!(
            line, "     Compiling my-app v0.1.0",
            "label should be right-aligned past the glyph margin"
        );
    }

    #[test]
    fn glyph_line_keeps_the_label_column() {
        let plain = render("", "Finished", "in 2.31s", &Style::new());
        let marked = render("+", "Finished", "in 2.31s", &Style::new());

        let label_end = |line: &str| line.find("Finished").map(|i| i + "Finished".len());
        assert_eq!(
            label_end(&plain),
            label_end(&marked),
            "a glyph must not shift the label column"
        );
        assert!(
            marked.starts_with("+ "),
            "glyph should occupy the left margin, got {marked:?}"
        );
    }

    #[test]
    fn long_label_is_not_truncated() {
        let line = render("", "Downloading", "kotlin-stdlib", &Style::new());
        assert!(
            line.contains("Downloading kotlin-stdlib"),
            "an over-wide label should push the message, not clip, got {line:?}"
        );
    }

    #[test]
    fn empty_message_leaves_no_trailing_space() {
        let line = render("", "Finished", "", &Style::new());
        assert_eq!(line, "      Finished", "trailing whitespace should be trimmed");
    }

    #[test]
    fn continuation_aligns_under_the_message_column() {
        let status = render("", "Compiling", "my-app", &Style::new());
        let message_column = status.find("my-app").expect("message present");
        assert_eq!(
            continuation_indent(),
            message_column,
            "note() and detail() should line up with the message above them"
        );
    }

    #[test]
    fn quiet_shows_only_warnings_and_errors() {
        assert!(visible(Level::Important, Verbosity::Quiet));
        assert!(!visible(Level::Normal, Verbosity::Quiet));
        assert!(!visible(Level::Detail, Verbosity::Quiet));
    }

    #[test]
    fn normal_hides_only_detail() {
        assert!(visible(Level::Important, Verbosity::Normal));
        assert!(visible(Level::Normal, Verbosity::Normal));
        assert!(!visible(Level::Detail, Verbosity::Normal));
    }

    #[test]
    fn verbose_shows_everything() {
        assert!(visible(Level::Important, Verbosity::Verbose));
        assert!(visible(Level::Normal, Verbosity::Verbose));
        assert!(visible(Level::Detail, Verbosity::Verbose));
    }
}
