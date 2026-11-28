//! Formatting helpers that keep credential material out of `Debug` output.

use std::fmt;

use http::HeaderMap;
use url::Url;

/// Placeholder printed instead of secret material.
pub(crate) const REDACTED: &str = "<redacted>";

/// Prints `<redacted>` for secret values (via `{:?}`).
pub(crate) struct Redacted;

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Prints a URL without user info, query or fragment, which is where
/// credentials (basic auth, `?key=`) travel.
pub(crate) struct RedactedUrl<'a>(pub(crate) &'a Url);

impl fmt::Debug for RedactedUrl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = self.0;
        write!(f, "\"{}://", url.scheme())?;
        if !url.username().is_empty() || url.password().is_some() {
            write!(f, "{REDACTED}@")?;
        }
        if let Some(host) = url.host_str() {
            f.write_str(host)?;
        }
        if let Some(port) = url.port() {
            write!(f, ":{port}")?;
        }
        f.write_str(url.path())?;
        if url.query().is_some() {
            write!(f, "?{REDACTED}")?;
        }
        f.write_str("\"")
    }
}

/// Prints header names only; values may be credentials.
pub(crate) struct HeaderNames<'a>(pub(crate) &'a HeaderMap);

impl fmt::Debug for HeaderNames<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

/// Prints map keys only; values may be credentials.
pub(crate) struct MapKeys<'a, V>(pub(crate) &'a std::collections::BTreeMap<String, V>);

impl<V> fmt::Debug for MapKeys<'_, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}
