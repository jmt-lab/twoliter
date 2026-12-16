//! TPM PCR prediction for Bottlerocket images, with disk, GPT, filesystem and
//! PE helpers shared with other tools.

pub mod aws;
mod cli;
pub mod diskfs;
pub mod efi;
pub mod error;
pub mod gpt;
pub mod image;
pub mod pcrs;
pub mod pe;
pub mod platform;
pub mod predict;

pub use cli::{predict_ami, predict_disk, run};
