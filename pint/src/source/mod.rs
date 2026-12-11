//! The edo sources and vendors pint registers (docs/pint/08, "Sources").
//!
//! * `kit-image` source and vendor: external kits from OCI registries, ported from the PoC, or
//!   from local OCI layouts ([`oci_layout`]) for `local-path` pins.
//! * `lookaside`: external files by sha512, with the upstream URL as a fallback.

pub mod kit_image;
pub mod kit_image_vendor;
pub mod lookaside;
pub(crate) mod oci_layout;

pub use kit_image::{KIT_METADATA_LABEL, KitImageSource, KitMetadata, KitRef};
pub use kit_image_vendor::KitImageVendor;
pub use lookaside::LookasideSource;
