//! pint's single top-level error. Each module defines its own error and forwards it here.

use snafu::Snafu;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub))]
pub enum Error {
    #[snafu(transparent)]
    Tools { source: crate::tools::stage::Error },

    #[snafu(display("failed to start the async runtime: {source}"))]
    Runtime { source: std::io::Error },
}

pub type Result<T> = std::result::Result<T, Error>;
