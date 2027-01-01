//! The servers besides the relay a show goes out on: any number of RTMP and
//! WHIP ones, each with how it takes the program.
//!
//! Keep the RTMP stream key or full WHIP URL separate from the saved
//! configuration. The destination's [`Id`] identifies its secret.

mod store;
pub use store::{Change, DestinationError, Patch, Store, check_private, default_path};

use std::collections::HashSet;

use anyhow::Context;
use moq_egress::Endpoint;
use url::Url;

use crate::sharing::{AudioCodec, Encode};

/// A destination's identity, which its secret is kept under. Unique across
/// shows, and never reused, so a new destination never finds an old one's key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Id(String);

impl Id {
	/// One no destination has had.
	pub fn fresh() -> Self {
		Self(format!("{:016x}", rand::random::<u64>()))
	}

	pub fn as_str(&self) -> &str {
		&self.0
	}
}

/// How a destination is published to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
	Rtmp,
	Whip,
}

impl Protocol {
	/// What an address of `scheme` speaks, if anything the studio does.
	fn of(scheme: &str) -> Option<Self> {
		match scheme {
			"rtmp" | "rtmps" => Some(Self::Rtmp),
			"http" | "https" => Some(Self::Whip),
			_ => None,
		}
	}

	pub fn name(self) -> &'static str {
		match self {
			Self::Rtmp => "RTMP",
			Self::Whip => "WHIP",
		}
	}
}

/// One server a show goes out on, as its stream file keeps it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Saved {
	pub id: Id,
	/// A display name.
	pub name: String,
	/// Where it is, with nothing secret in it: an RTMP server and app, or a
	/// WHIP server's scheme, host, and port.
	pub url: Url,
	/// Whether going live sends to it.
	#[serde(default = "on")]
	pub on: bool,
	/// How it takes the program's sound, independently of video quality.
	#[serde(default, skip_serializing_if = "AudioCodec::is_opus")]
	pub audio: AudioCodec,
	/// How it takes the picture.
	#[serde(default)]
	pub encode: Encode,
}

fn on() -> bool {
	true
}

impl Saved {
	/// What it is published with.
	pub fn protocol(&self) -> Option<Protocol> {
		Protocol::of(self.url.scheme())
	}

	/// Where to publish, given the secret kept for it.
	pub fn endpoint(&self, secret: &str) -> anyhow::Result<Endpoint> {
		endpoint(&self.url, secret)
	}
}

fn endpoint(url: &Url, secret: &str) -> anyhow::Result<Endpoint> {
	Ok(match Protocol::of(url.scheme()) {
		Some(Protocol::Rtmp) => Endpoint::rtmp(url.clone(), secret)?,
		// Never quoted by the error, since the address is the secret.
		Some(Protocol::Whip) => Endpoint::whip(secret.parse().context("its saved address is not one")?)?,
		None => anyhow::bail!("{}:// is not RTMP or WHIP", url.scheme()),
	})
}

fn canonical_rtmp_url(mut url: Url) -> Url {
	if matches!(url.scheme(), "rtmp" | "rtmps") {
		let app = url.path().trim_matches('/').to_owned();
		url.set_path(&format!("/{app}"));
	}
	url
}

/// Refuse a list no show can go out on.
pub fn validate(destinations: &[Saved]) -> anyhow::Result<()> {
	let mut seen = HashSet::new();
	for destination in destinations {
		let Saved { id, name, url, .. } = destination;
		anyhow::ensure!(seen.insert(id), "two destinations have the id {}", id.as_str());
		anyhow::ensure!(
			destination.protocol().is_some(),
			"destination `{name}` is at {}://, which is not RTMP or WHIP",
			url.scheme()
		);
		anyhow::ensure!(
			destination.protocol() != Some(Protocol::Whip) || destination.audio == AudioCodec::Opus,
			"destination `{name}` uses WHIP, which requires Opus audio"
		);
		destination
			.encode
			.validate()
			.with_context(|| format!("destination `{name}`"))?;
	}
	Ok(())
}

/// The name a new `protocol` destination goes by, past those `taken`.
pub fn name(protocol: Protocol, taken: &[Saved]) -> String {
	(1..)
		.map(|number| format!("{} {number}", protocol.name()))
		.find(|name| taken.iter().all(|other| other.name != *name))
		.expect("one of endless names is free")
}

/// An address as typed, split into what the stream file keeps and what the
/// credential store does.
#[derive(Clone, PartialEq, Eq)]
pub struct Typed {
	pub url: Url,
	/// What to keep for it, or `None` to leave what is kept.
	pub secret: Option<String>,
}

/// An omitted address keeps the saved endpoint. A supplied WHIP URL is
/// always a replacement, even when it equals the public origin.
fn typed(protocol: Protocol, address: Option<&str>, key: &str, saved: Option<&Saved>) -> Result<Typed, String> {
	let address = match (address, saved) {
		(Some(address), _) => address,
		(None, Some(saved)) if saved.protocol() == Some(Protocol::Whip) && protocol == Protocol::Whip => {
			return Ok(Typed {
				url: saved.url.clone(),
				secret: None,
			});
		}
		(None, Some(saved)) => saved.url.as_str(),
		(None, None) => return Err("destination URL required".into()),
	};
	let (address, key) = (address.trim(), key.trim());
	if address.is_empty() {
		return Err(format!("Type the {} server's address.", protocol.name()));
	}
	// Without the address, which may hold a secret and shows on screen.
	let mut url: Url = address
		.parse()
		.map_err(|err| format!("This is not an address: {err}."))?;
	if Protocol::of(url.scheme()) != Some(protocol) {
		return Err(match protocol {
			Protocol::Rtmp => "An RTMP address starts with rtmp:// or rtmps://.",
			Protocol::Whip => "A WHIP address starts with https://.",
		}
		.into());
	}
	let said = |err: moq_egress::Error| format!("This address does not work: {err}.");
	match protocol {
		Protocol::Rtmp => {
			let mut secret = (!key.is_empty()).then(|| key.to_string());
			if secret.is_none()
				&& let Some((app, stream)) = split(&url)
			{
				url.set_path(&app);
				url.set_query(None);
				secret = Some(stream);
			}
			url = canonical_rtmp_url(url);
			// The scheme's rules hold whichever key it is.
			Endpoint::rtmp(url.clone(), secret.as_deref().unwrap_or("kept")).map_err(said)?;
			// Never sent to another server than it was typed for.
			let kept = saved.is_some_and(|saved| canonical_rtmp_url(saved.url.clone()) == url);
			if secret.is_none() && !kept {
				return Err("Type the stream key the server gave you.".into());
			}
			Ok(Typed { url, secret })
		}
		Protocol::Whip => {
			Endpoint::whip(url.clone()).map_err(said)?;
			let secret = url.to_string();
			url.set_path("");
			url.set_query(None);
			url.set_fragment(None);
			let _ = url.set_username("");
			let _ = url.set_password(None);
			Ok(Typed {
				url,
				secret: Some(secret),
			})
		}
	}
}

/// An RTMP address that ends in its stream key, as its app and that key,
/// whose query is the key's.
fn split(url: &Url) -> Option<(String, String)> {
	let (app, key) = url.path().trim_start_matches('/').split_once('/')?;
	if key.is_empty() {
		return None;
	}
	let key = match url.query() {
		Some(query) => format!("{key}?{query}"),
		None => key.to_string(),
	};
	Some((app.to_string(), key))
}

#[cfg(test)]
mod test;
