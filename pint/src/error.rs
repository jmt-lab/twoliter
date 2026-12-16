//! pint's single top-level error. Each module defines its own error and forwards it here.

use snafu::Snafu;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub))]
pub enum Error {
    #[snafu(transparent)]
    Tools { source: crate::tools::stage::Error },

    #[snafu(transparent)]
    Load { source: crate::load::Error },

    #[snafu(transparent)]
    Cli { source: crate::cli::Error },

    #[snafu(display("invalid project: {source}"))]
    Validation {
        source: crate::model::ValidationError,
    },

    #[snafu(display("failed to lower the project to edo: {source}"))]
    Lower { source: crate::lower::Error },

    #[snafu(transparent)]
    Migrate { source: crate::migrate::Error },

    #[snafu(transparent)]
    Publish { source: crate::publish::Error },
}

pub type Result<T> = std::result::Result<T, Error>;
