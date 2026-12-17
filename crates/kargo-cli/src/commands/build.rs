//! Build command implementation.

use miette::Result;

use kargo_ops::ops_build::{self, BuildOptions};

pub async fn exec(opts: &BuildOptions) -> Result<()> {
    let cwd = std::env::current_dir().map_err(kargo_util::errors::KargoError::Io)?;

    // Every declared target, not the first one: a multiplatform project is
    // built by one command, and `--target` narrows it back to one.
    let built = ops_build::build_all(&cwd, opts).await?;

    if !built.success() {
        std::process::exit(kargo_util::errors::EXIT_BUILD);
    }

    Ok(())
}
