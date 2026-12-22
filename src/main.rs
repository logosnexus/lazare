//! Command-line entry point for Lazare.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

// R2-02: the musl default allocator made parallel carving slower than one
// thread and blew the R5 budget. Keep the platform allocator everywhere else.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    let code = match lazare::cli::run() {
        Ok(code) => code,
        Err(err) => {
            lazare::ui::fatal(&err);
            1
        }
    };
    // Let the display thread print everything that is queued before exiting.
    lazare::ui::shutdown();
    // D-649: a `--log-file` that stopped short is an output that was asked
    // for and not written, like a report that cannot be written: an error,
    // unless the run already ends with a more specific code.
    let code = if lazare::ui::log_failed() && matches!(code, 0 | 3) {
        1
    } else {
        code
    };
    std::process::exit(code);
}
