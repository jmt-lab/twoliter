use serde::de::Error;
use serde::{Deserialize, Deserializer};
use std::fmt::{Display, Formatter};

/// An OCI platform architecture, in Docker's spelling.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Architecture {
    Amd64,
    Arm64,
}

impl TryFrom<&str> for Architecture {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> anyhow::Result<Self> {
        match value {
            "x86_64" | "amd64" => Ok(Self::Amd64),
            "aarch64" | "arm64" => Ok(Self::Arm64),
            _ => anyhow::bail!("invalid architecture '{value}'"),
        }
    }
}

impl Display for Architecture {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Amd64 => "amd64",
            Self::Arm64 => "arm64",
        })
    }
}

#[derive(Deserialize, Debug)]
pub(crate) struct ManifestListView {
    pub manifests: Vec<ManifestView>,
}

#[derive(Deserialize, Debug, Clone)]
pub(crate) struct ManifestView {
    pub digest: String,
    pub platform: Option<Platform>,
}

#[derive(Deserialize, Debug, Clone)]
pub(crate) struct Platform {
    pub architecture: Architecture,
}

#[derive(Deserialize, Debug)]
pub(crate) struct IndexView {
    pub manifests: Vec<ManifestView>,
}

#[derive(Deserialize, Debug)]
pub(crate) struct ManifestLayoutView {
    pub layers: Vec<Layer>,
}

#[derive(Deserialize, Debug)]
pub(crate) struct Layer {
    pub digest: ContainerDigest,
}

#[derive(Debug)]
pub(crate) struct ContainerDigest(String);

impl<'de> Deserialize<'de> for ContainerDigest {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let digest = String::deserialize(deserializer)?;
        if !digest.starts_with("sha256:") {
            return Err(D::Error::custom(format!(
                "invalid digest detected in layer: {digest}"
            )));
        };
        Ok(Self(digest))
    }
}

impl Display for ContainerDigest {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.as_str())
    }
}
