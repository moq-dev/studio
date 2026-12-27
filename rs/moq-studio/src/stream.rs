//! Where a show streams: its relay, a failover relay, the broadcast's name, the
//! options, and the RTMP and WHIP servers it goes out on beside them, kept per
//! show in `<show>.stream.toml` beside its scene file rather than in it, since
//! the scene file is meant to be shared and names no relay. A relay's token and
//! a server's stream key go in the operating system's credential store, never
//! in a file. Each command-line flag wins over its setting for the run it
//! is given to, and is never written back.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context;
use url::Url;

use crate::destinations::{self, Id};
use crate::engine::{Destination, NoEndpoint, Output, Relay};
use crate::guests;
use crate::record::Recorder;

/// The broadcast path a show without one goes live at.
pub const BROADCAST: &str = "studio";

/// A secret to keep for a relay or a destination, or `None` to forget its saved
/// one.
pub type Token = (Account, Option<String>);

/// Whom a secret in the credential store signs in to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Account {
	/// A relay, by its address, whose secret is its token.
	Relay(Url),
	/// A destination, whose secret is its stream key, or a WHIP server's
	/// whole address.
	Destination(Id),
}

impl From<Url> for Account {
	fn from(url: Url) -> Self {
		Self::Relay(url)
	}
}

/// Its name as an error shows it, without a relay's query, which could carry a
/// token.
impl std::fmt::Display for Account {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Relay(url) => bare(url).fmt(f),
			Self::Destination(id) => write!(f, "destination/{}", id.as_str()),
		}
	}
}

/// Schemes the native MoQ client can use for a relay address.
const RELAY_SCHEMES: &[&str] = &["https", "http", "moqt", "moql", "ws", "wss", "tcp", "tls"];

/// Parse a relay address with the same transport rules as `moq-tokio`.
///
/// The UI uses this before saving or dialing, so a typo explains itself while
/// the streamer is still editing it rather than failing in a background dial.
pub(crate) fn relay_url(text: &str) -> Result<Url, String> {
	let text = text.trim();
	if text.is_empty() {
		return Err("Enter a relay address, such as https://relay.example/anon.".into());
	}
	if !text.contains("://") {
		return Err("Enter a relay URL with a scheme, such as https://relay.example/anon.".into());
	}
	let url = text.parse::<Url>().map_err(|err| match err {
		url::ParseError::EmptyHost => "A relay URL needs a host, such as https://relay.example/anon.".to_string(),
		url::ParseError::RelativeUrlWithoutBase => {
			"Enter a relay URL with a scheme, such as https://relay.example/anon.".to_string()
		}
		url::ParseError::InvalidPort => {
			"A relay URL needs a valid port, such as https://relay.example:443/anon.".to_string()
		}
		_ => "The relay URL's host or port is not valid.".to_string(),
	})?;
	let scheme = url.scheme();
	let supported = RELAY_SCHEMES.contains(&scheme) || (cfg!(unix) && scheme == "unix");
	if !supported {
		let unix = cfg!(unix).then_some(", or unix on this system").unwrap_or_default();
		return Err(format!(
			"Unsupported relay scheme `{scheme}`. Use https, http, moqt, moql, ws, wss, tcp, or tls{unix}."
		));
	}
	if scheme != "unix" && url.host_str().is_none_or(str::is_empty) {
		return Err(format!(
			"A `{scheme}` relay address needs a host, such as {scheme}://relay.example/anon."
		));
	}
	Ok(url)
}

/// What `<show>.stream.toml` holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Saved {
	/// The relay the program goes live on.
	pub relay: Option<Url>,
	/// A second relay to publish the same broadcast to, so a viewer linked to
	/// both resumes from it when the first fails.
	pub failover: Option<Url>,
	/// The broadcast path on the relays, [`BROADCAST`] when unset.
	pub broadcast: Option<String>,
	/// Whether the program video's canvas size encodes only while someone
	/// watches it.
	#[serde(skip_serializing_if = "std::ops::Not::not")]
	pub on_demand: bool,
	/// Where recordings are saved, the scene file's directory when unset.
	pub recordings: Option<PathBuf>,
	/// The room guests join, a path beneath the relay's.
	pub room: Option<String>,
	/// The key that signs guest tokens, a file `moq auth generate` writes.
	pub room_key: Option<PathBuf>,
	/// The join page a guest opens.
	pub join_page: Option<Url>,
	/// How long a join link works.
	#[serde(with = "humantime_serde")]
	pub guest_expiry: Option<Duration>,
	/// The RTMP and WHIP servers the program goes out on beside the relay.
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub destinations: Vec<destinations::Saved>,
}

impl Saved {
	/// Where these settings save recordings for the show at `scene`, with no
	/// flag over them.
	pub fn folder(&self, scene: &Path) -> PathBuf {
		match &self.recordings {
			Some(dir) => dir.clone(),
			None => scene
				.parent()
				.filter(|dir| !dir.as_os_str().is_empty())
				.unwrap_or(Path::new("."))
				.to_path_buf(),
		}
	}
}

/// What the command line sets for one run, over the show's saved settings.
#[derive(Clone, Debug, Default)]
pub struct Flags {
	pub relay: Option<Url>,
	/// Credentials for the relay, over the one in the credential store.
	pub tokens: Vec<moq_net::auth::Token>,
	pub failover: Option<Url>,
	/// A one-run failover credential from `MOQ_FAILOVER_TOKEN`.
	pub failover_token: Option<moq_net::auth::Token>,
	/// The first show's effective failover, even when absent. Opening another
	/// show or editing the address must never redirect the environment token.
	pub(crate) initial_failover: Arc<OnceLock<Option<Url>>>,
	pub broadcast: Option<String>,
	/// An optional value overriding the saved setting for this run.
	pub on_demand: Option<bool>,
	pub recordings: Option<PathBuf>,
	pub guests: guests::Config,
}

/// A saved setting together with the command-line value that wins for this
/// run. The value is computed without touching the credential store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layered<T> {
	pub value: T,
	pub overridden: bool,
}

impl<T> Layered<T> {
	fn resolve(flag: Option<T>, saved: impl FnOnce() -> T) -> Self {
		Self {
			overridden: flag.is_some(),
			value: flag.unwrap_or_else(saved),
		}
	}
}

impl<T> Layered<Option<T>> {
	fn optional(flag: Option<T>, saved: Option<T>) -> Self {
		Self::resolve(flag.map(Some), || saved)
	}

	/// The flag's value alone, for choosing which address owns a typed token.
	pub fn flag(self) -> Option<T> {
		self.overridden.then_some(self.value).flatten()
	}
}

/// The non-secret guest settings, layered independently so each control can
/// explain its own flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestLayers<'a> {
	pub room: Layered<Option<&'a str>>,
	pub room_key: Layered<Option<&'a Path>>,
	pub join_page: Layered<Option<&'a Url>>,
	pub guest_expiry: Layered<Option<Duration>>,
}

impl GuestLayers<'_> {
	fn config(self) -> guests::Config {
		guests::Config {
			room: self.room.value.map(str::to_owned),
			room_key: self.room_key.value.map(Path::to_path_buf),
			join_page: self.join_page.value.cloned(),
			guest_expiry: self.guest_expiry.value.map(Into::into),
		}
	}
}

/// Which of a stream's relays to dial: both to go live, and each on its own to
/// follow them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switched {
	pub relay: bool,
	pub failover: bool,
}

impl Default for Switched {
	fn default() -> Self {
		Self {
			relay: true,
			failover: true,
		}
	}
}

/// A show's stream settings, as saved and as this run's flags override them.
#[derive(Clone)]
pub struct Stream {
	/// `<show>.stream.toml`.
	path: PathBuf,
	saved: Saved,
	flags: Flags,
	/// Every other client flag a relay is dialed with.
	client: moq_tokio::connect::Config,
	quic: moq_tokio::quic::Config,
	credentials: Credentials,
	/// Each relay's client, shared by every clone, so watching, measuring,
	/// and going live dial from one socket per relay, which a fixed
	/// `--connect-bind` port can be bound for only once.
	clients: Arc<Mutex<Vec<Cached>>>,
}

/// A relay's client, by the address and tokens it was set up with.
struct Cached {
	url: Url,
	tokens: Vec<moq_net::auth::Token>,
	client: moq_tokio::Client,
}

impl Stream {
	/// The settings of the show at `scene`, as its stream file holds them, or
	/// none yet, under `flags`. Each relay is dialed as `client` and `quic`
	/// configure, with its token from `credentials`.
	pub fn load(
		scene: &Path,
		flags: Flags,
		client: moq_tokio::connect::Config,
		quic: moq_tokio::quic::Config,
		credentials: Credentials,
	) -> anyhow::Result<Self> {
		let path = path(scene);
		let saved = read(&path)?;
		if flags.failover_token.is_some() {
			flags.initial_failover.get_or_init(|| {
				Layered::optional(flags.failover.as_ref(), saved.failover.as_ref())
					.value
					.cloned()
			});
		}
		Ok(Self {
			path,
			saved,
			flags,
			client,
			quic,
			credentials,
			clients: Default::default(),
		})
	}

	/// The stream file.
	pub fn path(&self) -> &Path {
		&self.path
	}

	/// What the stream file holds.
	pub fn saved(&self) -> &Saved {
		&self.saved
	}

	pub fn relay_layered(&self) -> Layered<Option<&Url>> {
		Layered::optional(self.flags.relay.as_ref(), self.saved.relay.as_ref())
	}

	pub fn failover_layered(&self) -> Layered<Option<&Url>> {
		Layered::optional(self.flags.failover.as_ref(), self.saved.failover.as_ref())
	}

	pub fn broadcast_layered(&self) -> Layered<&str> {
		Layered::resolve(self.flags.broadcast.as_deref(), || {
			self.saved.broadcast.as_deref().unwrap_or(BROADCAST)
		})
	}

	pub fn on_demand_layered(&self) -> Layered<bool> {
		Layered::resolve(self.flags.on_demand, || self.saved.on_demand)
	}

	pub fn recordings_layered(&self) -> Layered<PathBuf> {
		self.folder(&self.saved)
	}

	pub fn guests_layered(&self) -> GuestLayers<'_> {
		self.guests_with(&self.saved)
	}

	pub fn relay_token_overridden(&self) -> bool {
		!self.flags.tokens.is_empty()
	}

	pub fn failover_token_overridden(&self) -> bool {
		!self.failover_tokens().is_empty()
	}

	/// Keep `tokens` and write `saved` to the stream file, all at once, so a
	/// crash leaves the old file or the new one. A token in either relay's
	/// address moves to the credential store first, so the file never holds
	/// one. A destination `saved` no longer lists has its stream key forgotten.
	/// A failure puts back every token it replaced, so a save never half
	/// lands.
	///
	/// Refuses a guests' room this studio could not join, and moves
	/// `recorder` to the folder the settings save recordings in. The show is
	/// open in this studio alone, so no other saves its settings meanwhile.
	///
	/// Blocks on the credential store: call it off the window's thread, and
	/// outside an async task.
	pub fn save(&mut self, mut saved: Saved, tokens: &[Token], recorder: &Recorder) -> anyhow::Result<()> {
		destinations::validate(&saved.destinations)?;
		let mut tokens = tokens.to_vec();
		let removed = self
			.saved
			.destinations
			.iter()
			.filter(|before| saved.destinations.iter().all(|after| after.id != before.id));
		tokens.extend(removed.map(|gone| (Account::Destination(gone.id.clone()), None)));
		for url in [&mut saved.relay, &mut saved.failover].into_iter().flatten() {
			if let Some(token) = take_token(url) {
				tokens.push((url.clone().into(), Some(token)));
			}
		}
		if let Some((account, _)) = tokens.first() {
			self.credentials.store(account)?;
		}
		let guests = self.guests_with(&saved);
		if guests != self.guests_layered() {
			let relay = Layered::optional(self.flags.relay.as_ref(), saved.relay.as_ref());
			guests.config().load(relay.value)?;
		}
		let folder = std::path::absolute(self.folder(&saved).value)?;
		// Only a move holds off a recording, for as long as the save blocks.
		let moving = (folder != recorder.dir())
			.then(|| recorder.moving(&folder))
			.transpose()?;
		let mut kept = Vec::new();
		let result = (|| {
			for (account, token) in &tokens {
				// A store that writes but cannot read still saves; only a failure
				// then cannot put back what it held.
				kept.push((account, self.credentials.get(account).map_err(|err| format!("{err:#}"))));
				self.credentials.set(account, token.as_deref())?;
			}
			self.write(&saved)
		})();
		if let Err(err) = result {
			// Every one is tried, so one the store refuses leaves the rest put back.
			let lost: Vec<String> = kept
				.iter()
				.rev()
				.filter_map(|(account, before)| {
					let restore = match before {
						Ok(token) => self.credentials.set(account, token.as_deref()).err()?,
						Err(unread) => anyhow::anyhow!("it could not be read: {unread}"),
					};
					Some(format!("{account} ({restore:#})"))
				})
				.collect();
			return Err(match lost.is_empty() {
				true => err,
				false => err.context(format!(
					"and the tokens kept before could not be put back for {}",
					lost.join(", ")
				)),
			});
		}
		if let Some(moving) = moving {
			moving.finish();
		}
		self.saved = saved;
		Ok(())
	}

	/// Write `saved` to the stream file, all at once.
	fn write(&self, saved: &Saved) -> anyhow::Result<()> {
		let text = toml::to_string(saved).context("cannot write the stream settings")?;
		// On disk before it replaces the old file, as a scene save is, so a
		// crash leaves one or the other whole; an error leaves the old one.
		crate::autosave::write_file(&self.path, &text).with_context(|| format!("writing {}", self.path.display()))?;
		Ok(())
	}

	/// The relay the program goes live on.
	pub fn relay(&self) -> Option<&Url> {
		self.relay_layered().value
	}

	/// The failover relay.
	pub fn failover(&self) -> Option<&Url> {
		self.failover_layered().value
	}

	/// Only the failover address resolved at startup may use the override.
	fn failover_tokens(&self) -> &[moq_net::auth::Token] {
		match self.flags.initial_failover.get() {
			Some(Some(url)) if self.failover() == Some(url) => self.flags.failover_token.as_slice(),
			_ => &[],
		}
	}

	/// The broadcast path on the relays.
	pub fn broadcast(&self) -> &str {
		self.broadcast_layered().value
	}

	/// Whether the canvas size encodes only while someone watches.
	pub fn on_demand(&self) -> bool {
		self.on_demand_layered().value
	}

	/// Where recordings are saved.
	pub fn recordings(&self) -> PathBuf {
		self.recordings_layered().value
	}

	/// The stream file sits beside the scene file, in the same default folder.
	fn folder(&self, saved: &Saved) -> Layered<PathBuf> {
		Layered::resolve(self.flags.recordings.clone(), || saved.folder(&self.path))
	}

	/// The guests' room, as the flags and the show set it.
	pub fn guests(&self) -> guests::Config {
		self.guests_layered().config()
	}

	/// Validate a pending save with exactly the settings used when joining.
	fn guests_with<'a>(&'a self, saved: &'a Saved) -> GuestLayers<'a> {
		let flags = &self.flags.guests;
		GuestLayers {
			room: Layered::optional(flags.room.as_deref(), saved.room.as_deref()),
			room_key: Layered::optional(flags.room_key.as_deref(), saved.room_key.as_deref()),
			join_page: Layered::optional(flags.join_page.as_ref(), saved.join_page.as_ref()),
			guest_expiry: Layered::optional(flags.guest_expiry.map(Into::into), saved.guest_expiry),
		}
	}

	/// The client flags, for the guests' room, which takes none of the
	/// relay's address or credentials.
	pub fn client(&self) -> moq_tokio::connect::Config {
		self.client.clone()
	}

	/// The QUIC tuning every relay is dialed with.
	pub fn quic(&self) -> &moq_tokio::quic::Config {
		&self.quic
	}

	/// Each relay `switched` on, the preferred first, with its token, as a
	/// client ready to dial it: the one set up before for the same address
	/// and tokens, if any.
	///
	/// Blocks on the credential store: call it off the window's thread, and
	/// outside an async task. Call it inside the tokio runtime, where each
	/// client binds its socket.
	pub fn relays(&self, switched: Switched) -> anyhow::Result<Vec<Relay>> {
		// Each relay's client binds its own socket, so a fixed port would be
		// bound twice, by the one watched and the one gone live to.
		anyhow::ensure!(
			self.client.bind.is_none_or(|bind| bind.port() == 0) || self.relay().is_none() || self.failover().is_none(),
			"a failover relay cannot share a fixed --connect-bind port with the relay; leave the port 0, or remove the failover"
		);
		let dials = self.dials(switched)?;
		let mut clients = self.clients.lock().unwrap();
		// A relay no longer set, or set with other tokens, lets go of its
		// socket before another binds one.
		let current = [self.relay(), self.failover()];
		clients.retain(|cached| current.contains(&Some(&cached.url)));
		dials
			.into_iter()
			.map(|(url, tokens)| {
				if let Some(cached) = clients
					.iter()
					.find(|cached| cached.url == url && cached.tokens == tokens)
				{
					return Ok(Relay {
						client: cached.client.clone(),
						url,
					});
				}
				clients.retain(|cached| cached.url != url);
				let client = self
					.client
					.clone()
					.init(self.quic.clone())
					.map(|client| client.with_credentials(tokens.clone()))
					.with_context(|| format!("cannot set up the relay {}", crate::engine::air::endpoint(&url)))?;
				clients.push(Cached {
					url: url.clone(),
					tokens,
					client: client.clone(),
				});
				Ok(Relay { client, url })
			})
			.collect()
	}

	/// Each relay `switched` on, the preferred first, with the tokens it is
	/// dialed with: the flags' for the relay they name, none for an address
	/// that carries its own `?jwt=`, or its own from the credential store, so
	/// one relay's never reach another.
	fn dials(&self, switched: Switched) -> anyhow::Result<Vec<(Url, Vec<moq_net::auth::Token>)>> {
		let picked = [
			(switched.relay, self.relay(), self.flags.tokens.as_slice()),
			(switched.failover, self.failover(), self.failover_tokens()),
		];
		picked
			.into_iter()
			.filter_map(|(on, url, flagged)| Some((on.then_some(url?)?, flagged)))
			.map(|(url, flagged)| {
				let carried = url.query_pairs().any(|(key, _)| key == "jwt");
				let tokens = match (flagged, carried) {
					([], true) => Vec::new(),
					([], false) => match self.credentials.get(&url.clone().into())? {
						Some(token) => vec![token.parse().map_err(|err| anyhow::anyhow!("{err}"))?],
						None => Vec::new(),
					},
					(tokens, _) => tokens.to_vec(),
				};
				Ok((url.clone(), tokens))
			})
			.collect()
	}

	/// Where going live with the relays `switched` on sends the program.
	///
	/// Blocks as [`relays`](Self::relays) does.
	pub fn destination(&self, switched: Switched) -> anyhow::Result<Destination> {
		let relays = self.relays(switched)?;
		anyhow::ensure!(!relays.is_empty(), "no relay is set; set one in Settings, Destinations");
		Ok(Destination {
			relays,
			broadcast: self.broadcast().to_string(),
			on_demand: self.on_demand(),
			outputs: self.outputs(),
		})
	}

	/// Each destination switched on, with its stream key. One that cannot be
	/// published to, such as with no key kept on this computer, says why, so
	/// the rest go out without it.
	///
	/// Blocks on the credential store, as [`relays`](Self::relays) does.
	pub fn outputs(&self) -> Vec<Output> {
		let on = self.saved.destinations.iter().filter(|destination| destination.on);
		on.map(|destination| {
			let endpoint = match self.credentials.get(&Account::Destination(destination.id.clone())) {
				Ok(Some(secret)) => destination
					.endpoint(&secret)
					.map_err(|err| NoEndpoint::Invalid(format!("{err:#}"))),
				// As on another computer, or a show copied from one.
				Ok(None) => Err(NoEndpoint::Invalid(
					"this computer's credential store has no key for it; type it in Settings, Destinations".into(),
				)),
				Err(err) => Err(NoEndpoint::Unread(format!("{err:#}"))),
			};
			Output {
				id: destination.id.clone(),
				name: destination.name.clone(),
				encode: destination.encode,
				audio: destination.audio,
				url: destination.url.clone(),
				endpoint,
			}
		})
		.collect()
	}
}

/// What the stream file at `path` holds, or none yet.
pub(crate) fn read(path: &Path) -> anyhow::Result<Saved> {
	match std::fs::read_to_string(path) {
		Ok(text) => parse(&text).with_context(|| format!("reading {}", path.display())),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
		Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
	}
}

fn parse(text: &str) -> anyhow::Result<Saved> {
	let mut table: toml::Table = text.parse()?;
	// The names a renamed show had, which nothing reads anymore; the next save
	// drops them.
	table.remove("earlier");
	let saved: Saved = table.try_into()?;
	destinations::validate(&saved.destinations)?;
	Ok(saved)
}

/// `show.stream.toml` for `show.toml`.
pub(crate) fn path(scene: &Path) -> PathBuf {
	let mut name = scene.file_stem().unwrap_or(scene.as_os_str()).to_os_string();
	name.push(".stream.toml");
	scene.with_file_name(name)
}

/// Whether the address `url` carries a token that [saving](Stream::save)
/// takes out of it, its query's `jwt` as decoded, however it is written.
pub fn carries_token(url: &str) -> bool {
	Url::parse(url.trim()).is_ok_and(|url| url.query_pairs().any(|(key, _)| key == "jwt"))
}

/// `url` without the token its `?jwt=` carries, to show.
pub fn redacted(url: &Url) -> String {
	let mut url = url.clone();
	take_token(&mut url);
	url.to_string()
}

/// Take the token out of `url`'s `?jwt=`, if it has one, leaving the rest of
/// its query.
fn take_token(url: &mut Url) -> Option<String> {
	let mut token = None;
	let kept: Vec<(String, String)> = url
		.query_pairs()
		.filter_map(|(key, value)| match key == "jwt" {
			true => {
				token = Some(value.into_owned());
				None
			}
			false => Some((key.into_owned(), value.into_owned())),
		})
		.collect();
	token.as_ref()?;
	match kept.is_empty() {
		true => url.set_query(None),
		false => {
			url.query_pairs_mut().clear().extend_pairs(kept);
		}
	}
	token
}

/// `url` without a query or a fragment, which a token could ride: what the
/// credential store keeps its token under.
fn bare(url: &Url) -> Url {
	let mut url = url.clone();
	url.set_query(None);
	url.set_fragment(None);
	url
}

/// What the credential store keeps tokens under.
const SERVICE: &str = "live.kixel.studio";

/// The operating system's credential store, where relay tokens are kept, one
/// per relay address, and stream keys, one per destination.
#[derive(Clone)]
pub struct Credentials(Result<Arc<keyring_core::CredentialStore>, String>);

impl Credentials {
	/// This system's store: the Secret Service on Linux, the login keychain on
	/// macOS, the Credential Manager on Windows. One that cannot open says why
	/// whenever it is used.
	pub fn system() -> Self {
		Self(open().map_err(|err| format!("{err:#}")))
	}

	/// A store in memory, for tests.
	#[cfg(test)]
	pub fn memory() -> Self {
		let store: Arc<keyring_core::CredentialStore> = keyring_core::mock::Store::new().expect("a mock store");
		Self(Ok(store))
	}

	/// The secret kept for `account`, if any. Without a store, a relay has
	/// none: one that needs no token still connects, one that does refuses the
	/// connection, and saving a token says why it cannot. A destination always
	/// has one, so not reading it is an error.
	///
	/// Blocks on the store, which may ask the user to unlock it: call it off
	/// the window's thread, and outside an async task.
	pub fn get(&self, account: &Account) -> anyhow::Result<Option<String>> {
		if let (Err(err), Account::Relay(_)) = (&self.0, account) {
			tracing::warn!(%err, "no credential store, so the relay is dialed without a token");
			return Ok(None);
		}
		match self.entry(account)?.get_password() {
			Ok(secret) => Ok(Some(secret)),
			Err(keyring_core::Error::NoEntry) => Ok(None),
			Err(err) => {
				Err(err).with_context(|| format!("cannot read the {} from the credential store", secret(account)))
			}
		}
	}

	/// Keep `token` for `account`, or forget its secret with `None`.
	///
	/// Blocks as [`get`](Self::get) does.
	pub fn set(&self, account: &Account, token: Option<&str>) -> anyhow::Result<()> {
		let entry = self.entry(account)?;
		match token {
			Some(token) => entry
				.set_password(token)
				.with_context(|| format!("cannot save the {} in the credential store", secret(account))),
			None => match entry.delete_credential() {
				Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
				Err(err) => {
					Err(err).with_context(|| format!("cannot forget the {} in the credential store", secret(account)))
				}
			},
		}
	}

	/// Check the store before changing any secrets, so a missing store never
	/// triggers a rollback of changes we could not have made.
	fn store(&self, account: &Account) -> anyhow::Result<&Arc<keyring_core::CredentialStore>> {
		self.0.as_ref().map_err(|err| {
			let hint = match account {
				Account::Relay(_) => {
					", or pass --connect-token / MOQ_CONNECT_TOKEN for the primary relay or MOQ_FAILOVER_TOKEN for the failover relay"
				}
				Account::Destination(_) => "",
			};
			anyhow::anyhow!(
				"Studio could not open the system credential store ({err}). Start your system keyring and restart Studio{hint}"
			)
		})
	}

	/// The entry for `account`, under its [name](Account), which holds nothing
	/// secret.
	fn entry(&self, account: &Account) -> anyhow::Result<keyring_core::Entry> {
		let store = self.store(account)?;
		let modifiers: Option<&HashMap<&str, &str>> = None;
		store
			.build(SERVICE, &account.to_string(), modifiers)
			.context("cannot use the credential store")
	}
}

/// What `account`'s secret is, for an error.
fn secret(account: &Account) -> &'static str {
	match account {
		Account::Relay(_) => "relay's token",
		Account::Destination(_) => "destination's key",
	}
}

/// Open this system's credential store.
fn open() -> anyhow::Result<Arc<keyring_core::CredentialStore>> {
	#[cfg(target_os = "linux")]
	let store: Arc<keyring_core::CredentialStore> = zbus_secret_service_keyring_store::Store::new()?;
	#[cfg(target_os = "macos")]
	let store: Arc<keyring_core::CredentialStore> = apple_native_keyring_store::keychain::Store::new()?;
	#[cfg(windows)]
	let store: Arc<keyring_core::CredentialStore> = windows_native_keyring_store::Store::new()?;
	#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
	anyhow::bail!("this system has no credential store the studio knows");
	#[cfg(any(target_os = "linux", target_os = "macos", windows))]
	Ok(store)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn relay_urls_accept_every_native_transport() {
		for scheme in ["https", "http", "moqt", "moql", "ws", "wss", "tcp", "tls"] {
			assert_eq!(
				relay_url(&format!("{scheme}://relay.example/anon")).unwrap().scheme(),
				scheme
			);
		}
		#[cfg(unix)]
		assert_eq!(relay_url("unix:///tmp/moq.sock").unwrap().scheme(), "unix");
	}

	#[test]
	fn relay_urls_reject_missing_scheme_unsupported_scheme_and_hostless_transport() {
		assert!(relay_url("relay.example/anon").unwrap_err().contains("with a scheme"));
		assert!(
			relay_url("ftp://relay.example/anon")
				.unwrap_err()
				.contains("Unsupported relay scheme")
		);
		assert!(relay_url("https://").unwrap_err().contains("needs a host"));
		assert!(
			relay_url("https://relay.example:44333333/anon")
				.unwrap_err()
				.contains("valid port")
		);
		assert!(
			relay_url("https://relay example/anon")
				.unwrap_err()
				.contains("host or port is not valid")
		);
	}

	fn stream(dir: &Path, flags: Flags) -> Stream {
		Stream::load(
			&dir.join("show.toml"),
			flags,
			Default::default(),
			Default::default(),
			Credentials::memory(),
		)
		.unwrap()
	}

	/// A save that cannot write its file leaves every token as it was, the
	/// ones given and the one an address carries alike.
	#[cfg(unix)]
	#[tokio::test]
	async fn a_failed_save_puts_back_the_tokens() {
		let dir = tempfile::tempdir().unwrap();
		let recorder = Recorder::idle(dir.path());
		let mut stream = stream(dir.path(), Flags::default());
		let a: Url = "https://a.example/".parse().unwrap();
		let b: Url = "https://b.example/".parse().unwrap();
		stream.credentials.set(&a.clone().into(), Some("old")).unwrap();
		// Read as none yet, but written through to a folder that is not there.
		std::os::unix::fs::symlink(dir.path().join("gone").join("show.stream.toml"), &stream.path).unwrap();
		let saved = Saved {
			relay: Some("https://b.example/?jwt=new".parse().unwrap()),
			..Default::default()
		};
		stream
			.save(saved, &[(a.clone().into(), Some("newer".into()))], &recorder)
			.expect_err("the file cannot be written");
		assert_eq!(stream.credentials.get(&a.into()).unwrap().as_deref(), Some("old"));
		assert_eq!(stream.credentials.get(&b.into()).unwrap(), None);
		assert_eq!(stream.saved, Saved::default(), "and the settings are as they were");
	}

	/// The settings round-trip through the file beside the scene file, which
	/// a token in a relay's address never reaches: the credential store takes
	/// it, and the address keeps the rest of its query.
	#[tokio::test]
	async fn saves_beside_the_scene_file_without_a_token() {
		let dir = tempfile::tempdir().unwrap();
		let recorder = Recorder::idle(dir.path());
		let mut first = stream(dir.path(), Flags::default());
		assert_eq!(first.path(), dir.path().join("show.stream.toml"));
		assert_eq!(first.broadcast(), BROADCAST);
		let saved = Saved {
			relay: Some("https://relay.example/anon?jwt=secret&keep=1".parse().unwrap()),
			broadcast: Some("friday".into()),
			on_demand: true,
			guest_expiry: Some(Duration::from_secs(3600)),
			..Default::default()
		};
		first.save(saved, &[], &recorder).unwrap();
		let text = std::fs::read_to_string(first.path()).unwrap();
		assert!(!text.contains("secret"), "the token reached the file: {text}");

		let second = Stream::load(
			&dir.path().join("show.toml"),
			Flags::default(),
			Default::default(),
			Default::default(),
			first.credentials.clone(),
		)
		.unwrap();
		let relay = second.relay().unwrap().clone();
		assert_eq!(relay.as_str(), "https://relay.example/anon?keep=1");
		assert_eq!(second.broadcast(), "friday");
		assert!(second.on_demand());
		assert_eq!(
			second.guests().guest_expiry.map(Duration::from),
			Some(Duration::from_secs(3600))
		);
		assert_eq!(
			second.credentials.get(&relay.into()).unwrap().as_deref(),
			Some("secret")
		);
	}

	/// A destination's key goes to the credential store and never the file, is
	/// read back to go live with, and is forgotten with the destination, but
	/// not by a save that fails, which leaves both as they were.
	#[tokio::test]
	async fn a_destination_keeps_its_key_in_the_store() {
		use crate::destinations::Protocol;
		let dir = tempfile::tempdir().unwrap();
		let recorder = Recorder::idle(dir.path());
		let mut stream = stream(dir.path(), Flags::default());
		let destination = |protocol, address: &str| {
			let typed = destinations::typed(protocol, address, "", None).unwrap();
			let id = Id::fresh();
			let token = (Account::Destination(id.clone()), typed.secret);
			let saved = destinations::Saved {
				id,
				name: protocol.name().into(),
				url: typed.url,
				on: true,
				audio: Default::default(),
				encode: Default::default(),
			};
			(saved, token)
		};
		let (mut rtmp, rtmp_key) = destination(Protocol::Rtmp, "rtmps://live.example.com/app/rtmp-secret");
		rtmp.audio = crate::sharing::AudioCodec::Aac;
		let (whip, whip_key) = destination(Protocol::Whip, "https://whip.example.com/in/whip-secret");
		let off = destinations::Saved {
			on: false,
			..destination(Protocol::Rtmp, "rtmps://off.example.com/app/off-secret").0
		};
		let keyless = destination(Protocol::Rtmp, "rtmps://new.example.com/app/lost").0;
		let both = Saved {
			destinations: vec![rtmp.clone(), off, whip.clone(), keyless],
			..Default::default()
		};
		stream.save(both.clone(), &[rtmp_key, whip_key], &recorder).unwrap();
		let text = std::fs::read_to_string(stream.path()).unwrap();
		assert!(!text.contains("secret"), "a key reached the file: {text}");
		assert_eq!(read(stream.path()).unwrap(), both, "and the rest is in it");

		let outputs = stream.outputs();
		let endpoint = |of: &destinations::Saved, secret: &str| Ok(of.endpoint(secret).unwrap());
		let [first, second, third] = &outputs[..] else {
			panic!("the ones on, not {outputs:?}")
		};
		assert_eq!(first.endpoint, endpoint(&rtmp, "rtmp-secret"));
		assert_eq!(first.audio, crate::sharing::AudioCodec::Aac);
		assert_eq!(second.audio, crate::sharing::AudioCodec::Opus);
		assert_eq!(
			second.endpoint,
			endpoint(&whip, "https://whip.example.com/in/whip-secret")
		);
		let Err(NoEndpoint::Invalid(missing)) = &third.endpoint else {
			panic!("it has no key: {third:?}")
		};
		assert!(missing.contains("no key"), "{missing}");
		let mut locked = Stream {
			credentials: Credentials(Err("it is locked".into())),
			..stream.clone()
		};
		for output in locked.outputs() {
			assert!(
				matches!(&output.endpoint, Err(NoEndpoint::Unread(why)) if why.contains("locked")),
				"{output:?}"
			);
		}

		let account = Account::Destination(rtmp.id.clone());
		let kept = |stream: &Stream| stream.credentials.get(&account).unwrap();
		let without = Saved {
			destinations: vec![whip],
			..Default::default()
		};
		let refused = locked.save(without.clone(), &[], &recorder).unwrap_err();
		let refused = format!("{refused:#}");
		assert!(refused.contains("Start your system keyring"), "{refused}");
		assert!(!refused.contains("--connect-token"), "{refused}");
		assert!(!refused.contains("could not be put back"), "{refused}");
		assert_eq!(locked.saved(), &both);
		// Nothing replaces a folder, so the file cannot be written.
		let file = stream.path().to_path_buf();
		std::fs::remove_file(&file).unwrap();
		std::fs::create_dir(&file).unwrap();
		stream
			.save(without.clone(), &[], &recorder)
			.expect_err("the file cannot be written");
		assert_eq!(kept(&stream).as_deref(), Some("rtmp-secret"));
		assert_eq!(stream.saved(), &both);
		std::fs::remove_dir(&file).unwrap();

		stream.save(without, &[], &recorder).unwrap();
		assert_eq!(kept(&stream), None, "forgotten with it");
	}

	/// A flag wins over the saved setting for its run, and saving another
	/// setting never writes the flag's value back.
	#[tokio::test]
	async fn flags_win_and_are_never_saved() {
		let dir = tempfile::tempdir().unwrap();
		let recorder = Recorder::idle(dir.path());
		let saved = Saved {
			relay: Some("https://saved.example/".parse().unwrap()),
			broadcast: Some("saved".into()),
			..Default::default()
		};
		stream(dir.path(), Flags::default())
			.save(saved, &[], &recorder)
			.unwrap();
		let flags = Flags {
			relay: Some("https://flag.example/".parse().unwrap()),
			on_demand: Some(true),
			..Default::default()
		};
		let mut flagged = stream(dir.path(), flags);
		assert_eq!(flagged.relay().unwrap().as_str(), "https://flag.example/");
		assert_eq!(flagged.broadcast(), "saved");
		assert!(flagged.on_demand());
		assert!(
			flagged.relay_layered().overridden
				&& flagged.on_demand_layered().overridden
				&& !flagged.broadcast_layered().overridden
		);
		assert!(!flagged.guests_layered().room.overridden);

		flagged
			.save(
				Saved {
					broadcast: Some("renamed".into()),
					..flagged.saved().clone()
				},
				&[],
				&recorder,
			)
			.unwrap();
		let reread = stream(dir.path(), Flags::default());
		assert_eq!(reread.relay().unwrap().as_str(), "https://saved.example/");
		assert_eq!(reread.broadcast(), "renamed");
		assert!(!reread.on_demand());
	}

	/// A save that changes the recordings folder moves the recorder there
	/// before the file lands; one that cannot move it, as while recording, is
	/// refused, and one that leaves the folder never holds off a recording.
	#[tokio::test]
	async fn a_new_folder_moves_the_recorder() {
		let dir = tempfile::tempdir().unwrap();
		let recorder = Recorder::idle(dir.path());
		let mut stream = stream(dir.path(), Flags::default());
		let folder = Saved {
			recordings: Some(dir.path().join("videos")),
			..Default::default()
		};
		let busy = recorder.moving(dir.path()).unwrap();
		stream
			.save(folder.clone(), &[], &recorder)
			.expect_err("the recorder is already moving");
		assert_eq!(stream.saved(), &Saved::default());
		drop(busy);
		stream.save(folder.clone(), &[], &recorder).unwrap();
		assert_eq!(recorder.dir(), dir.path().join("videos"));

		let unmoved = Saved {
			broadcast: Some("show".into()),
			..folder
		};
		let _busy = recorder.moving(dir.path()).unwrap();
		stream.save(unmoved, &[], &recorder).expect("the folder is not moving");
	}

	/// A guests' room is checked as it is set, against the relay it is set
	/// beside, while a save that leaves the room alone still lands.
	#[tokio::test]
	async fn a_room_is_checked_against_its_relay() {
		let dir = tempfile::tempdir().unwrap();
		let recorder = Recorder::idle(dir.path());
		let key = dir.path().join("room.jwk");
		crate::guests::tests::key("show/room", &[""], &[""])
			.to_file(&key)
			.unwrap();
		let mut stream = stream(dir.path(), Flags::default());
		let room = |relay: &str| Saved {
			relay: Some(relay.parse().unwrap()),
			room: Some("room".into()),
			room_key: Some(key.clone()),
			..Default::default()
		};
		let refused = stream
			.save(room("https://relay.example/other"), &[], &recorder)
			.unwrap_err();
		assert!(format!("{refused:#}").contains("scope"), "{refused:#}");
		assert_eq!(read(stream.path()).unwrap(), Saved::default());

		let saved = room("https://relay.example/show");
		stream.save(saved.clone(), &[], &recorder).unwrap();
		std::fs::remove_file(&key).unwrap();
		let unrelated = Saved {
			on_demand: true,
			..saved
		};
		stream.save(unrelated, &[], &recorder).unwrap();
		assert!(read(stream.path()).unwrap().on_demand);
	}

	/// The names a rename noted before still load, and the next save drops
	/// them.
	#[tokio::test]
	async fn a_renamed_shows_earlier_names_load() {
		let dir = tempfile::tempdir().unwrap();
		let recorder = Recorder::idle(dir.path());
		let text = "broadcast = \"friday\"\nguest_expiry = \"1h\"\nearlier = [\"Old\", \"Older\"]\n";
		std::fs::write(dir.path().join("show.stream.toml"), text).unwrap();
		let mut stream = stream(dir.path(), Flags::default());
		assert_eq!(stream.broadcast(), "friday");
		let saved = stream.saved().clone();
		assert_eq!(saved.guest_expiry, Some(Duration::from_secs(3600)));
		stream.save(saved.clone(), &[], &recorder).unwrap();
		assert!(!std::fs::read_to_string(stream.path()).unwrap().contains("earlier"));
		assert_eq!(read(stream.path()).unwrap(), saved);
	}

	/// An unknown key is refused rather than dropped on the next save.
	#[test]
	fn refuses_an_unknown_setting() {
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("show.stream.toml"), "relays = []\n").unwrap();
		let loaded = Stream::load(
			&dir.path().join("show.toml"),
			Flags::default(),
			Default::default(),
			Default::default(),
			Credentials::memory(),
		);
		assert!(loaded.is_err());
	}

	/// Each relay switched on is dialed with its own token: the flags' for the
	/// relay they name, and the store's for the failover.
	#[test]
	fn each_relay_gets_its_own_token() {
		let dir = tempfile::tempdir().unwrap();
		let relay: Url = "https://a.example/".parse().unwrap();
		let failover: Url = "https://b.example/".parse().unwrap();
		let client = moq_tokio::connect::Config::default();
		let credentials = Credentials::memory();
		credentials.set(&failover.clone().into(), Some("b-token")).unwrap();
		let flags = Flags {
			relay: Some(relay.clone()),
			tokens: vec!["a-token".parse().unwrap()],
			failover: Some(failover.clone()),
			..Default::default()
		};
		let load = |client: moq_tokio::connect::Config| {
			Stream::load(
				&dir.path().join("show.toml"),
				flags.clone(),
				client,
				Default::default(),
				credentials.clone(),
			)
			.unwrap()
		};
		let stream = load(client);
		let token = |token: &str| -> Vec<moq_net::auth::Token> { vec![token.parse().unwrap()] };
		let dials = stream.dials(Switched::default()).unwrap();
		assert_eq!(dials, [(relay, token("a-token")), (failover.clone(), token("b-token"))]);
		let alone = Switched {
			relay: false,
			failover: true,
		};
		assert_eq!(stream.dials(alone).unwrap(), [(failover.clone(), token("b-token"))]);
		let env_stream = Stream::load(
			&dir.path().join("show.toml"),
			Flags {
				failover_token: Some("fixture".parse().unwrap()),
				..flags
			},
			Default::default(),
			Default::default(),
			credentials,
		)
		.unwrap();
		assert!(env_stream.failover_token_overridden());
		let with_override = env_stream.dials(Switched::default()).unwrap();
		assert_eq!(with_override[0], dials[0]);
		assert_eq!(with_override[1], (failover, token("fixture")));
		let none = Switched {
			relay: false,
			failover: false,
		};
		assert!(stream.destination(none).is_err(), "nothing to send");
	}

	#[test]
	fn the_failover_token_stays_with_the_initial_address() {
		let first = tempfile::tempdir().unwrap();
		let second = tempfile::tempdir().unwrap();
		let flags = || Flags {
			failover_token: Some("fixture".parse().unwrap()),
			..Default::default()
		};
		let without_address = flags();
		let empty = stream(first.path(), without_address.clone());
		assert!(!empty.failover_token_overridden());

		let a: Url = "https://a.example/".parse().unwrap();
		let b: Url = "https://b.example/".parse().unwrap();
		for (dir, url) in [(&first, &a), (&second, &b)] {
			std::fs::write(dir.path().join("show.stream.toml"), format!("failover = '{url}'")).unwrap();
		}
		let run = flags();
		let mut show = stream(first.path(), run.clone());
		assert!(show.failover_token_overridden());
		assert!(show.dials(Switched::default()).unwrap()[0].1 == ["fixture".parse().unwrap()]);
		show.saved.failover = Some(b.clone());
		for other in [show, stream(second.path(), run), stream(second.path(), without_address)] {
			other.credentials.set(&b.clone().into(), Some("stored")).unwrap();
			assert!(!other.failover_token_overridden());
			assert!(other.dials(Switched::default()).unwrap()[0].1 == ["stored".parse().unwrap()]);
		}
	}

	/// An address carries a token wherever saving would take one out of it,
	/// its key percent-encoded included, and only there.
	#[test]
	fn a_token_is_found_as_saving_finds_it() {
		for url in [
			"https://relay.example/anon?jwt=abc",
			" https://relay.example/anon?%6awt=abc ",
			"https://relay.example/anon?x=1&jwt=abc",
		] {
			assert!(carries_token(url), "{url}");
			let mut parsed: Url = url.trim().parse().unwrap();
			assert!(!redacted(&parsed).contains("abc"), "shown without it: {url}");
			assert_eq!(take_token(&mut parsed).as_deref(), Some("abc"), "{url}");
		}
		for url in [
			"https://relay.example/anon",
			"https://relay.example/anon?notjwt=abc",
			"https://relay.example/jwt=abc",
			"not a url ?jwt=abc",
		] {
			assert!(!carries_token(url), "{url}");
		}
	}

	/// An address carrying its own `?jwt=` dials with it, without the
	/// credential store, which may not open at all.
	#[test]
	fn a_token_in_the_address_needs_no_store() {
		let dir = tempfile::tempdir().unwrap();
		let relay: Url = "https://a.example/?jwt=x".parse().unwrap();
		let flags = Flags {
			relay: Some(relay.clone()),
			..Default::default()
		};
		let broken = Credentials(Err("no Secret Service".into()));
		let stream = Stream::load(
			&dir.path().join("show.toml"),
			flags,
			Default::default(),
			Default::default(),
			broken,
		)
		.unwrap();
		assert_eq!(stream.dials(Switched::default()).unwrap(), [(relay, Vec::new())]);
	}

	/// Without a credential store, a relay that needs no token still dials,
	/// tokenless, while saving a token says why it cannot.
	#[tokio::test]
	async fn a_relay_without_a_token_needs_no_store() {
		let dir = tempfile::tempdir().unwrap();
		let relay: Url = "https://a.example/".parse().unwrap();
		let flags = Flags {
			relay: Some(relay.clone()),
			..Default::default()
		};
		let broken = Credentials(Err("no Secret Service".into()));
		let mut stream = Stream::load(
			&dir.path().join("show.toml"),
			flags,
			Default::default(),
			Default::default(),
			broken,
		)
		.unwrap();
		assert_eq!(
			stream.dials(Switched::default()).unwrap(),
			[(relay.clone(), Vec::new())]
		);
		let recorder = Recorder::idle(dir.path());
		let refused = stream
			.save(
				Saved {
					relay: Some(relay.clone()),
					..Default::default()
				},
				&[(relay.into(), Some("secret".into()))],
				&recorder,
			)
			.unwrap_err();
		let refused = format!("{refused:#}");
		assert!(refused.contains("no Secret Service"), "{refused}");
		assert!(
			refused.contains("Start your system keyring and restart Studio"),
			"{refused}"
		);
		assert!(refused.contains("--connect-token / MOQ_CONNECT_TOKEN"), "{refused}");
		assert!(refused.contains("MOQ_FAILOVER_TOKEN"), "{refused}");
		assert_eq!(
			refused.matches("Start your system keyring and restart Studio").count(),
			1
		);
		assert!(
			!refused.contains("tokens kept before could not be put back"),
			"{refused}"
		);
	}

	/// Watching, measuring, and going live share one client per relay, so a
	/// fixed `--connect-bind` port is bound once, and a failover, which
	/// would bind it again, is refused.
	#[tokio::test]
	async fn a_relay_is_set_up_once() {
		let dir = tempfile::tempdir().unwrap();
		let recorder = Recorder::idle(dir.path());
		let relay: Url = "https://a.example/".parse().unwrap();
		let free = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
		let mut client = moq_tokio::connect::Config::default();
		client.bind = Some(free.local_addr().unwrap());
		drop(free);
		let mut stream = Stream::load(
			&dir.path().join("show.toml"),
			Flags::default(),
			client,
			Default::default(),
			Credentials::memory(),
		)
		.unwrap();
		stream
			.save(
				Saved {
					relay: Some(relay.clone()),
					..Default::default()
				},
				&[],
				&recorder,
			)
			.unwrap();
		let only = Switched {
			relay: true,
			failover: false,
		};
		let _watching = stream.relays(Switched::default()).unwrap();
		stream.relays(only).expect("the bound port is reused");
		stream.clone().destination(only).expect("so is going live's");
		assert_eq!(stream.clients.lock().unwrap().len(), 1);

		// A failover beside it would bind the port a second time, so the
		// pair is refused, whichever is switched on.
		let mut paired = stream.clone();
		paired
			.save(
				Saved {
					relay: Some(relay),
					failover: Some("https://b.example/".parse().unwrap()),
					..Default::default()
				},
				&[],
				&recorder,
			)
			.unwrap();
		let refused = paired.relays(only).err().expect("a fixed port with a failover");
		assert!(format!("{refused:#}").contains("--connect-bind"), "{refused:#}");
	}
}
