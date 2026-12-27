use std::fmt;

use moq_tokio::RedactedUrl;
use url::Url;

use crate::{Error, Result};

/// Where a destination takes the stream, checked when it is made.
///
/// Printing one leaves out its secrets: an RTMP server's stream key, and all of a WHIP address
/// past its host and port, since a key is as often in its path as in its query.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Endpoint(pub(crate) Protocol);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum Protocol {
	Rtmp { url: Url, key: String },
	Whip { url: Url },
}

impl Endpoint {
	/// Publish on `key` at `rtmp://host[:port]/<app>`, or `rtmps://` to encrypt it.
	///
	/// The URL holds the app alone. A key left on its end is refused rather than sent where a
	/// server would log it.
	pub fn rtmp(url: Url, key: impl Into<String>) -> Result<Self> {
		let key = key.into();
		if !matches!(url.scheme(), "rtmp" | "rtmps") {
			return Err(Error::Endpoint("an RTMP address starts with rtmp:// or rtmps://"));
		}
		if url.host().is_none() {
			return Err(Error::Endpoint("the address has no host"));
		}
		if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
			return Err(Error::Endpoint(
				"an RTMP address has no user, password, query, or fragment; put what the service gave you in the stream key",
			));
		}
		let app = url.path().trim_matches('/');
		if app.is_empty() || app.contains('/') {
			return Err(Error::Endpoint(
				"an RTMP address ends in one app name, such as rtmp://host/live, with the stream key apart",
			));
		}
		if key.is_empty() {
			return Err(Error::Endpoint("an RTMP destination needs a stream key"));
		}
		Ok(Self(Protocol::Rtmp { url, key }))
	}

	/// Publish to the WHIP endpoint at `url`, over `https://` or `http://`.
	///
	/// A query is sent as given, and a user and password as HTTP basic authentication. A bearer
	/// token cannot be sent yet (<https://github.com/moq-dev/moq/issues/14566>).
	pub fn whip(url: Url) -> Result<Self> {
		if !matches!(url.scheme(), "http" | "https") {
			return Err(Error::Endpoint("a WHIP address starts with https:// or http://"));
		}
		if url.host().is_none() {
			return Err(Error::Endpoint("the address has no host"));
		}
		Ok(Self(Protocol::Whip { url }))
	}

	/// `message` without the stream key, which an RTMP server may quote back, whole or without its
	/// query. A WHIP server's words never reach an error, nor does the URL dialed.
	pub(crate) fn redact(&self, message: String) -> String {
		let Protocol::Rtmp { key, .. } = &self.0 else {
			return message;
		};
		let name = key.split('?').next().filter(|name| !name.is_empty());
		let message = message.replace(key, "…");
		name.map_or_else(|| message.clone(), |name| message.replace(name, "…"))
	}
}

impl fmt::Display for Endpoint {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match &self.0 {
			Protocol::Rtmp { url, .. } => RedactedUrl::new(url).fmt(f),
			Protocol::Whip { url } => f.write_str(&url.origin().ascii_serialization()),
		}
	}
}

impl fmt::Debug for Endpoint {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Endpoint({self})")
	}
}
