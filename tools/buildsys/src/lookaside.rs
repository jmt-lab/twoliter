/*!
Naming of external files and their location in the lookaside cache.

An external file is stored in the lookaside cache at `<base>/<name>/<sha512>/<name>`, where
`<name>` is the file's local name: its manifest `path`, or else the last segment of its upstream
URL.
*/
use crate::manifest::ExternalFile;
use snafu::{ensure, OptionExt, ResultExt, Snafu};
use std::path::PathBuf;
use url::Url;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("Bad file name '{}'", path.display()))]
    ExternalFileName { path: PathBuf },

    #[snafu(display("Bad file url '{}': {}", url, source))]
    ExternalFileUrl {
        url: String,
        source: url::ParseError,
    },

    #[snafu(display("Failed to get path segments from URL '{}'", url))]
    UrlPathSegments { url: String },
}

pub type Result<T> = std::result::Result<T, Error>;

/// Returns the last path segment of `url`.
pub fn url_file_name(url: &str) -> Result<PathBuf> {
    let parsed = Url::parse(url).context(ExternalFileUrlSnafu { url })?;
    let name = parsed
        .path_segments()
        .context(ExternalFileNameSnafu { path: url })?
        .next_back()
        .context(ExternalFileNameSnafu { path: url })?;
    Ok(name.into())
}

/// Returns the local file name of an external file: its `path` if set, else the last segment of
/// its URL. The name must be a single path component.
pub fn external_file_name(f: &ExternalFile) -> Result<PathBuf> {
    let url_file_name = url_file_name(&f.url)?;
    let path = f.path.clone().unwrap_or(url_file_name);
    ensure!(
        path.components().count() == 1,
        ExternalFileNameSnafu { path }
    );
    Ok(path)
}

/// Returns the lookaside cache URL of the file `name` with hash `sha512`:
/// `<base>/<name>/<sha512>/<name>`, with each segment percent-encoded.
pub fn lookaside_url(base: &Url, name: &str, sha512: &str) -> Result<Url> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| UrlPathSegmentsSnafu { url: base.clone() }.build())?
        .extend([name, sha512, name]);
    Ok(url)
}

#[cfg(test)]
mod test {
    use super::*;

    fn external_file(url: &str, path: Option<&str>) -> ExternalFile {
        ExternalFile {
            path: path.map(PathBuf::from),
            sha512: "abc".into(),
            url: url.into(),
            force_upstream: None,
            bundle_modules: None,
            bundle_root_path: None,
            bundle_output_path: None,
        }
    }

    #[test]
    fn lookaside_url_layout() {
        let base = Url::parse("https://cache.bottlerocket.aws").unwrap();
        assert_eq!(
            lookaside_url(&base, "pkg-1.0.tar.gz", "deadbeef")
                .unwrap()
                .as_str(),
            "https://cache.bottlerocket.aws/pkg-1.0.tar.gz/deadbeef/pkg-1.0.tar.gz"
        );
    }

    #[test]
    fn lookaside_url_keeps_base_path() {
        let base = Url::parse("https://example.com/mirror/cache").unwrap();
        assert_eq!(
            lookaside_url(&base, "a.tar", "00").unwrap().as_str(),
            "https://example.com/mirror/cache/a.tar/00/a.tar"
        );
    }

    #[test]
    fn lookaside_url_encodes_segments() {
        let base = Url::parse("https://example.com").unwrap();
        assert_eq!(
            lookaside_url(&base, "a b?#%.tar", "00").unwrap().as_str(),
            "https://example.com/a%20b%3F%23%25.tar/00/a%20b%3F%23%25.tar"
        );
        // A slash in a name stays inside one segment.
        assert_eq!(
            lookaside_url(&base, "a/b", "00").unwrap().as_str(),
            "https://example.com/a%2Fb/00/a%2Fb"
        );
    }

    #[test]
    fn lookaside_url_rejects_cannot_be_a_base() {
        let base = Url::parse("mailto:someone@example.com").unwrap();
        assert!(matches!(
            lookaside_url(&base, "a", "00"),
            Err(Error::UrlPathSegments { .. })
        ));
    }

    #[test]
    fn external_file_name_from_url_or_path() {
        let f = external_file("https://example.com/dl/pkg-1.0.tar.gz?x=1", None);
        assert_eq!(
            external_file_name(&f).unwrap(),
            PathBuf::from("pkg-1.0.tar.gz")
        );
        let f = external_file("https://example.com/dl/download", Some("pkg-1.0.tar.gz"));
        assert_eq!(
            external_file_name(&f).unwrap(),
            PathBuf::from("pkg-1.0.tar.gz")
        );
    }

    #[test]
    fn external_file_name_must_be_one_component() {
        let f = external_file("https://example.com/a.tar", Some("../a.tar"));
        assert!(matches!(
            external_file_name(&f),
            Err(Error::ExternalFileName { .. })
        ));
        let f = external_file("not a url", None);
        assert!(matches!(
            external_file_name(&f),
            Err(Error::ExternalFileUrl { .. })
        ));
    }
}
