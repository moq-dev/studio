use std::fmt;

use moq_tokio::RedactedUrl;
use percent_encoding::percent_decode_str;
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
	pub fn rtmp(mut url: Url, key: impl Into<String>) -> Result<Self> {
		let key = key.into();
		if !matches!(url.scheme(), "rtmp" | "rtmps") {
			return Err(Error::Endpoint("an RTMP address starts with rtmp:// or rtmps://"));
		}
		if url.host().is_none() {
			return Err(Error::Endpoint("the address has no host"));
		}
		if url.port() == Some(0) {
			return Err(Error::Endpoint("an RTMP address cannot use port 0"));
		}
		if let Some(url::Host::Domain(host)) = url.host()
			&& (host.is_empty()
				|| host
					.bytes()
					.any(|byte| byte.is_ascii_control() || byte == b'%' || byte == b'/')
				|| rustls::pki_types::ServerName::try_from(host.to_owned()).is_err())
		{
			return Err(Error::Endpoint("the RTMP address has an invalid hostname"));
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
		if key.trim().is_empty() {
			return Err(Error::Endpoint("an RTMP destination needs a stream key"));
		}
		if key.bytes().any(|byte| byte.is_ascii_control()) {
			return Err(Error::Endpoint("an RTMP stream key has no ASCII control characters"));
		}
		// RTMP app paths have one canonical spelling. WHIP paths are HTTP resources and
		// intentionally retain a trailing slash when present.
		url.set_path(&format!("/{app}"));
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
		if url.port() == Some(0) {
			return Err(Error::Endpoint("a WHIP address cannot use port 0"));
		}
		if url.fragment().is_some() {
			return Err(Error::Endpoint("a WHIP address has no fragment"));
		}
		Ok(Self(Protocol::Whip { url }))
	}

	/// `message` without the stream key, which an RTMP server may quote back, whole or without its
	/// query. A WHIP server's words never reach an error, nor does the URL dialed.
	pub(crate) fn redact(&self, message: String) -> String {
		match &self.0 {
			Protocol::Rtmp { key, .. } => {
				let mut secrets = vec![key.clone()];
				if let Some(name) = key.split('?').next().filter(|name| !name.is_empty()) {
					secrets.push(name.to_owned());
				}
				if let Some((_, query)) = key.split_once('?') {
					for part in query.split('&') {
						let raw = part.split_once('=').map_or(part, |(_, value)| value);
						if !raw.is_empty() {
							secrets.push(raw.to_owned());
						}
					}
					for (_, value) in url::form_urlencoded::parse(query.as_bytes()) {
						if !value.is_empty() {
							secrets.push(value.into_owned());
						}
					}
				}
				let mut decoded = Vec::new();
				for secret in &secrets {
					if let Ok(value) = percent_decode_str(secret).decode_utf8()
						&& value != *secret
					{
						decoded.push(value.into_owned());
					}
				}
				secrets.extend(decoded);
				secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
				secrets.dedup();
				let mut message = message;
				for secret in secrets {
					message = message.replace(&secret, "…");
				}
				message
			}
			Protocol::Whip { url } => {
				let mut message = message;
				// Replace the most specific values first. This still protects secrets when an
				// upstream error includes only a component of the URL.
				let mut secrets = vec![url.as_str().to_owned()];
				let mut add = |value: &str| {
					if value.is_empty() || value == "/" {
						return;
					}
					secrets.push(value.to_owned());
					if let Ok(decoded) = percent_decode_str(value).decode_utf8()
						&& !decoded.is_empty()
					{
						secrets.push(decoded.into_owned());
					}
				};
				add(url.username());
				add(url.password().unwrap_or_default());
				add(url.path());
				if let Some(query) = url.query() {
					add(query);
					for part in query.split('&') {
						add(part.split_once('=').map_or(part, |(_, value)| value));
					}
					for (_, value) in url::form_urlencoded::parse(query.as_bytes()) {
						add(&value);
					}
				}
				secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
				for secret in secrets {
					message = message.replace(&secret, "…");
				}
				message
			}
		}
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
