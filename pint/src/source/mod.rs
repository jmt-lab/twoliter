//! The edo sources and vendors pint registers (docs/pint/08, "Sources").
//!
//! * `kit-image` source and vendor: external kits from OCI registries, ported from the PoC, or
//!   from local OCI layouts ([`oci_layout`]) for `local-path` pins.
//! * `lookaside`: external files by sha512, with the upstream URL as a fallback.
//! * `image-alias` vendor: edo-core's `image` vendor with repository aliases, for an SDK that a
//!   per-image override renames.
//! * `twoliter-image` source: the SDK of a legacy project, verified against the digest
//!   `Twoliter.lock` records.

pub mod image_alias;
pub mod kit_image;
pub mod kit_image_vendor;
pub mod lookaside;
pub(crate) mod oci_layout;
pub mod ocilot_resolver;
pub mod twoliter_image;

pub use image_alias::ImageAliasVendor;
pub use kit_image::{KIT_METADATA_LABEL, KitImageSource, KitMetadata, KitRef};
pub use kit_image_vendor::KitImageVendor;
pub use lookaside::LookasideSource;
pub use ocilot_resolver::OcilotResolver;
pub use twoliter_image::TwoliterImageSource;
