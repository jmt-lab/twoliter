//! Publishing on the host (docs/pint/10): the library calls behind `pint publish`.

pub mod kit;

use snafu::Snafu;
use std::path::PathBuf;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("{source}"))]
    Pubsys { source: pubsys::Error },

    #[snafu(display("{source}"))]
    Setup {
        #[snafu(source(from(pubsys_setup::Error, Box::new)))]
        source: Box<pubsys_setup::Error>,
    },

    #[snafu(display("invalid pubsys arguments: {message}"))]
    Args { message: String },

    #[snafu(display("{message}"))]
    Missing { message: String },

    #[snafu(display("failed to read the infra config {}: {source}", path.display()))]
    InfraConfig {
        path: PathBuf,
        #[snafu(source(from(pubsys_config::Error, Box::new)))]
        source: Box<pubsys_config::Error>,
    },

    #[snafu(display("{}: {source}", path.display()))]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("{what}: {source}"))]
    Oci {
        what: String,
        #[snafu(source(from(ocilot::error::Error, Box::new)))]
        source: Box<ocilot::error::Error>,
    },

    #[snafu(display("invalid kit archive {}: {message}", path.display()))]
    KitArchive { path: PathBuf, message: String },
}

pub type Result<T> = std::result::Result<T, Error>;
