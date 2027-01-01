//! Guests: people who join the studio's room from a web page, whose camera and
//! screen become broadcast sources.
//!
//! The room is a path prefix on the studio's relay. Inviting a guest signs a
//! short-lived token that publishes only under its own `<identity>/`, and
//! hands it to the join page in a link's fragment, which no server logs. The
//! guest publishes `<identity>/camera.hang` and `<identity>/screen.hang`, as
//! [`@moq/room`](https://www.npmjs.com/package/@moq/room) does, and the studio adds
//! each as a [`Source::Broadcast`] in no scene when it is
//! announced. Only the room key
//! mints those tokens, so guests can make the studio hold at most two sources
//! per name it signed for.
//!
//! A token cannot be revoked, and the relay ends a session at its expiry. So
//! while a guest is in the room, the studio signs them a fresh token every half
//! `--guest-expiry` and publishes it at `.renew/<identity>/<generation>`,
//! which only their token may subscribe to. The join page presents each one in
//! band. Removing a guest from scenes stops their renewals, across restarts,
//! until a new link, which moves them to the next generation, so their last
//! token bounds how long they stay.
//!
//! A renewed guest also gets a return feed, the program with a mix-minus, at
//! `.return/<identity>/<generation>`, which only their token may read either;
//! see [`crate::feed`].

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path as StdPath, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context;
use moq_net::Path;
use moq_scene::{BroadcastPath, Collection, Draft, History, Item, Layer, Source};
use url::Url;

/// The guest page deployed by `.github/workflows/join.yml`.
pub(super) const JOIN_PAGE: &str = "https://join.studio.moq.dev/join/";

/// The prefix of each guest's renewed tokens, which the room's announcements
/// hide; [`Room::renewal_path`] names the rest. `js/studio` reads the same path.
const RENEW: &str = ".renew";

#[derive(Debug)]
pub(crate) enum GuestError {
	Missing,
}
impl std::fmt::Display for GuestError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("unknown guest")
	}
}
impl std::error::Error for GuestError {}

#[derive(Debug)]
pub(crate) struct RevokedGuest;

impl std::fmt::Display for RevokedGuest {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("the guest was removed")
	}
}

impl std::error::Error for RevokedGuest {}

/// The track holding a guest's renewed tokens, one group each. `js/studio` reads
/// the same name.
const TOKEN_TRACK: &str = "token";

/// The prefix of each guest's return feed, which the room's announcements hide;
/// [`Room::feed_path`] names the rest. `js/studio` reads the same path.
const RETURN: &str = ".return";

/// Where the studio's session in the room serves the program, which every
/// guest's return feed shows. The room's announcements hide it.
pub const PROGRAM: &str = ".program";

/// The shortest `--guest-expiry`: half of it must leave room for a renewal to
/// reach the guest and the relay before the token it replaces expires.
pub const MIN_EXPIRY: Duration = Duration::from_secs(60);

/// Why a room the studio is leaving refuses a change to what is kept beside its key.
const LEFT: &str = "the studio is leaving this room; try again once it has joined the next";

/// The two broadcasts a guest publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
	/// Camera and microphone, at `<identity>/camera.hang`.
	Camera,
	/// Screenshare, at `<identity>/screen.hang`.
	Screen,
}

impl Kind {
	/// The last segment of this kind's path.
	const fn segment(self) -> &'static str {
		match self {
			Self::Camera => "camera.hang",
			Self::Screen => "screen.hang",
		}
	}
}

/// The guest a room-relative broadcast `path` belongs to, and which of their
/// broadcasts it is, when it is one a link publishes: `camera.hang` or
/// `screen.hang` under a one-segment identity. Anything else the
/// `<identity>` prefix a token grants could publish names no guest or source.
fn guest(path: &Path) -> Option<(Path, Kind)> {
	// None when the first `/` is escaped, so it separates nothing.
	let identity = path.head(1)?;
	let kind = [Kind::Camera, Kind::Screen].into_iter().find(|kind| {
		identity
			.join(&Path::from_static(kind.segment()))
			.is_ok_and(|joined| joined == *path)
	})?;
	Some((identity, kind))
}

/// The guest flags, which win over the show's own guest settings for a run.
#[derive(usage_rs::Args, Clone, Debug, Default, PartialEq)]
#[usage(unknown_flags = "error", args_override_self = false)]
pub struct Config {
	/// The room guests join: a path under the relay's URL, which the studio's
	/// own connection must be allowed to subscribe to.
	#[usage(long)]
	pub room: Option<String>,

	/// The key that signs guest tokens, as `moq auth generate` writes it. Its
	/// scope must stay inside the room, so a stolen key cannot sign for the rest
	/// of the relay; an unscoped key is refused.
	#[usage(long, value_hint = usage_rs::ValueHint::FilePath, extensions("jwk", "json"))]
	pub room_key: Option<PathBuf>,

	/// The guest page URL (use `/join/` when self-hosting). Its link carries
	/// the room's relay URL, the guest's name, and its token in the fragment.
	/// Defaults to `https://join.studio.moq.dev/join/`.
	#[usage(long)]
	pub join_page: Option<Url>,

	/// How long a join link, and each token the studio renews it with, works. A
	/// guest in the room is renewed every half of this, so a guest removed from
	/// scenes is disconnected within it. At least a minute. Defaults to 4h.
	#[usage(long)]
	pub guest_expiry: Option<moq_tokio::cli::Duration>,
}

/// How long a join link works unless the show or a flag says otherwise.
pub const DEFAULT_EXPIRY: Duration = Duration::from_secs(4 * 3600);

impl Config {
	/// A room without an explicit key belongs to the show. Never generate a
	/// replacement for a mistyped --room-key or an unreadable existing key.
	pub fn prepare(
		&mut self,
		relay: Option<&Url>,
		scene: Option<&StdPath>,
		web: Option<&StdPath>,
	) -> anyhow::Result<()> {
		let Some(room) = &self.room else {
			anyhow::ensure!(
				self.room_key.is_none() && self.join_page.is_none() && self.guest_expiry.is_none(),
				"guest settings require --room"
			);
			return Ok(());
		};
		let relay = relay.context("--room requires --relay")?;
		let web = web
			.map(StdPath::canonicalize)
			.transpose()
			.context("opening --web-dir")?;
		if let Some(key) = &self.room_key {
			crate::destinations::check_private(key, web.as_deref(), "--room-key")?;
			return Ok(());
		}
		let mut dir = scene
			.and_then(StdPath::parent)
			.unwrap_or(StdPath::new("."))
			.join(".moq-studio");
		if let Some(file) = scene.and_then(StdPath::file_name) {
			dir.push(file);
		}
		let mut builder = std::fs::DirBuilder::new();
		builder.recursive(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::DirBuilderExt;
			builder.mode(0o700);
		}
		if let Some(web) = web {
			crate::destinations::check_private(&dir, Some(&web), "room state")?;
		}
		builder.create(&dir)?;
		let path = dir.join("room.jwk");
		if !path.try_exists()? {
			let root = Path::new(relay.path().trim_matches('/'))?.join(&Path::new(room)?)?;
			let scope = moq_auth::Scope::new(root.as_str(), moq_auth::Prefix::all(), moq_auth::Prefix::all());
			let key = moq_auth::Key::generate(moq_auth::Algorithm::ES256, Some(moq_auth::KeyId::random()))?
				.with_scope(scope)?;
			// Validate the whole configuration before committing the new key.
			Room::new(relay, room, key.clone(), self.page(), self.expiry())?;
			let mut file = tempfile::NamedTempFile::new_in(&dir)?;
			file.write_all(key.to_base64()?.as_bytes())?;
			file.as_file().sync_all()?;
			file.persist_noclobber(&path)?;
			#[cfg(unix)]
			std::fs::File::open(&dir)?.sync_all()?;
		}
		let key = moq_auth::Key::from_file(&path)?;
		let kid = key.kid.as_ref().context("generated room key has no ID")?.encode();
		let public = dir.join("public");
		std::fs::create_dir_all(&public)?;
		let verify = public.join(format!("{kid}.jwk"));
		crate::autosave::write_new(&verify, &key.public()?.to_base64()?)?;
		tracing::info!(path = %verify.display(), "trust this public room key on the relay's auth server");
		self.room_key = Some(path);
		Ok(())
	}

	fn page(&self) -> Url {
		self.join_page
			.clone()
			.unwrap_or_else(|| Url::parse(JOIN_PAGE).expect("default join page"))
	}

	fn expiry(&self) -> Duration {
		self.guest_expiry.map_or(DEFAULT_EXPIRY, Duration::from)
	}

	/// The path of the room these settings name, as [`Room::path`] gives it,
	/// whether or not its key loads.
	pub fn path(&self) -> Option<Path> {
		Path::new(self.room.as_deref()?).ok().filter(|path| !path.is_empty())
	}

	/// The room these settings describe on the relay at `connect`, or `None`
	/// without a room, remembering who was removed from scenes beside the room
	/// key.
	pub fn load(&self, connect: Option<&Url>) -> anyhow::Result<Option<Room>> {
		let (room, key) = match (&self.room, &self.room_key, &self.join_page) {
			(None, None, None) => return Ok(None),
			(Some(room), Some(key), _) => (room, key),
			_ => anyhow::bail!("guests need both a room and a room key"),
		};
		let page = self.page();
		let connect = connect.context("guests need a relay address")?;
		let removals = key.with_extension("guests.toml");
		let key = moq_auth::Key::from_file(key).with_context(|| format!("reading the room key {}", key.display()))?;
		let expiry = self.expiry();
		let room = Room::new(connect, room, key, page, expiry)?;
		Ok(Some(room.remember(removals)?))
	}
}

/// Replace the file at `path` with `text` whole, so a crash never leaves half
/// a file.
fn replace(path: &StdPath, text: &str) -> anyhow::Result<()> {
	crate::autosave::write_file(path, text).with_context(|| format!("writing {}", path.display()))?;
	Ok(())
}

#[cfg(test)]
fn carry_removal_file(from: &StdPath, to: &StdPath) -> anyhow::Result<()> {
	match std::fs::read_to_string(from) {
		Ok(text) => crate::autosave::write_file(to, &text)
			.with_context(|| format!("writing removed guests to {}", to.display())),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
		Err(err) => Err(err).with_context(|| format!("reading removed guests from {}", from.display())),
	}
}

/// The guests' file beside the room key, `room.guests.toml` for `room.jwk`.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Removals {
	/// The guests whose tokens are not renewed until the host makes them a new link.
	#[serde(default)]
	removed: BTreeSet<String>,
	/// Every invited identity, including generation zero. A restart must
	/// recognize them without trusting arbitrary announcements on the relay.
	#[serde(default)]
	generation: BTreeMap<String, u64>,
}

/// The studio's room: who was invited, and what each guest publishes.
pub struct Room {
	/// The room, relative to the studio's connection.
	path: Path,
	/// The room on the relay: what guest tokens are rooted at.
	root: Path,
	/// Where a guest dials: the relay at the room, without the studio's credentials.
	url: Url,
	key: moq_auth::Key,
	page: Url,
	expiry: Duration,
	participants: Mutex<BTreeMap<String, Participant>>,
	/// Where removals are kept, or `None` to keep them in memory alone.
	removals: Option<PathBuf>,
	/// Whether the studio is leaving the room, which changes its guests no more.
	left: AtomicBool,
	/// What that session publishes, once it dials.
	origin: OnceLock<moq_net::origin::Producer>,
}

/// One guest the studio knows of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Participant {
	/// The producer has issued an invite for this generation.
	pub invited: bool,
	/// Whether the guest's camera broadcast is announced.
	pub camera: bool,
	/// Whether the guest's screen broadcast is announced.
	pub screen: bool,
	/// Whether the host removed them from scenes since their newest link, which
	/// stops renewing their token, across restarts.
	pub removed: bool,
	/// How often a new link let them back in after a removal. Their renewals are
	/// published under it, so a token from before cannot read them.
	pub generation: u64,
}

impl Participant {
	/// Whether the studio renews their token: they are in the room, and the host
	/// has not removed them.
	pub fn renewed(&self) -> bool {
		// The join page announces the camera broadcast for as long as it is joined.
		self.camera && !self.removed
	}
}

/// A join link for one guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
	/// The join page, with the relay, name, and token in its fragment.
	pub link: Url,
	/// When the token, and so the link, stops working.
	pub expires: kio::clock::Wall,
}

impl Room {
	/// The room at `room` under the `connect` URL's path, whose guests `key`
	/// signs for and who join at `page` within `expiry`.
	///
	/// Refuses a key whose scope reaches outside the room, or that cannot sign a
	/// guest's claims, and a relay, page, or expiry no guest could join with.
	pub fn new(connect: &Url, room: &str, key: moq_auth::Key, page: Url, expiry: Duration) -> anyhow::Result<Self> {
		anyhow::ensure!(
			matches!(connect.scheme(), "https" | "http"),
			"guests join from a browser, which cannot dial {}://; connect over https://",
			connect.scheme()
		);
		anyhow::ensure!(
			connect.scheme() == "https" || local(connect),
			"a guest's browser blocks http:// to {} from a secure page; \
			 connect over https://, or over http:// only to this machine or the local network",
			connect.host_str().unwrap_or_default()
		);
		anyhow::ensure!(
			join_page_is_secure(&page),
			"browsers open the camera only on a secure page, so the join page must be https://, \
			 or http:// on localhost"
		);
		anyhow::ensure!(
			expiry >= MIN_EXPIRY,
			"a join link must last at least a minute, so a renewal reaches each guest before their token expires"
		);
		let path = Path::new(room).with_context(|| format!("invalid room `{room}`"))?;
		anyhow::ensure!(!path.is_empty(), "the room needs a path");
		let base = Path::new(connect.path().trim_matches('/')).context("invalid --relay path")?;
		let root = base.join(&path).context("the room path is too long")?;

		// Only the relay and the room: never the studio's own `?jwt=`.
		let mut url = connect.clone();
		url.set_query(None);
		url.set_fragment(None);
		let _ = url.set_username("");
		let _ = url.set_password(None);
		url.set_path(root.as_str());
		// The relay compares a token's root with the dialed path as sent, so a room
		// the URL would percent-encode could never match its guests' tokens.
		anyhow::ensure!(
			url.path().strip_prefix('/') == Some(root.as_str()),
			"the room `{room}` changes when written in a URL; use only letters, digits, and `-_.~`"
		);

		anyhow::ensure!(
			key.algorithm == moq_auth::Algorithm::ES256,
			"the room key must use ES256"
		);
		check_scope(&key, &root)?;
		let room = Self {
			path,
			root,
			url,
			key,
			page,
			expiry,
			participants: Mutex::default(),
			removals: None,
			left: AtomicBool::new(false),
			origin: Default::default(),
		};
		// Sign once now, so a key that cannot sign for guests or for the studio's
		// own session fails at startup.
		room.sign("guest", 0)?;
		room.sign_session()?;
		Ok(room)
	}

	/// Keep removals in the file at `path`, starting from those it holds, so a
	/// restart does not renew a guest the host removed.
	fn remember(mut self, path: PathBuf) -> anyhow::Result<Self> {
		let removals: Removals = match std::fs::read_to_string(&path) {
			Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?,
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => Removals::default(),
			Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
		};
		let participants = self.participants.get_mut().unwrap();
		for identity in removals.removed {
			participants.entry(identity).or_default().removed = true;
		}
		for (identity, generation) in removals.generation {
			let participant = participants.entry(identity).or_default();
			participant.generation = generation;
			participant.invited = !participant.removed;
		}
		self.removals = Some(path);
		Ok(self)
	}

	/// Finish pending writes and refuse new ones before the next room reads
	/// the guest file, so it sees every removal.
	pub fn leave(&self) {
		self.left.store(true, Ordering::SeqCst);
		drop(self.participants.lock().unwrap());
	}

	/// Apply `change` to `identity` once the file holds it, so a failed write
	/// leaves both as they were.
	fn change(
		&self,
		participants: &mut BTreeMap<String, Participant>,
		identity: &str,
		change: impl FnOnce(&mut Participant),
	) -> anyhow::Result<()> {
		// The caller holds `participants`, which `leave` waits on.
		anyhow::ensure!(!self.left.load(Ordering::SeqCst), LEFT);
		let before = participants.get(identity).cloned();
		change(participants.entry(identity.to_string()).or_default());
		let saved = self.save_removals(participants);
		if saved.is_err() {
			match before {
				Some(before) => {
					participants.insert(identity.to_string(), before);
				}
				None => {
					participants.remove(identity);
				}
			}
		}
		saved
	}

	/// Write the removals to their file, if they are kept in one.
	fn save_removals(&self, participants: &BTreeMap<String, Participant>) -> anyhow::Result<()> {
		let Some(path) = &self.removals else { return Ok(()) };
		let removed = participants.iter().filter(|(_, participant)| participant.removed);
		let generation = participants
			.iter()
			.filter(|(_, participant)| participant.invited || participant.removed);
		let removals = Removals {
			removed: removed.map(|(identity, _)| identity.clone()).collect(),
			generation: generation
				.map(|(identity, participant)| (identity.clone(), participant.generation))
				.collect(),
		};
		replace(path, &toml::to_string(&removals)?)
	}

	/// The room, relative to the studio's connection.
	pub fn path(&self) -> &Path {
		&self.path
	}

	/// Carry the latest removed-guest state after this room has finished its writes.
	#[cfg(test)]
	pub(crate) fn carry_removals_to(&self, to_key: &StdPath) -> anyhow::Result<()> {
		if let Some(from_key) = &self.removals {
			let to = to_key.with_extension("guests.toml");
			carry_removal_file(from_key, &to)?;
		}
		Ok(())
	}

	/// Every guest the studio knows of, by name.
	pub fn participants(&self) -> BTreeMap<String, Participant> {
		self.participants.lock().unwrap().clone()
	}

	/// Every guest the studio knows of or keeps a source for in `collection`,
	/// such as one saved with the show who has not joined this session, by
	/// name.
	pub fn known(&self, collection: &Collection) -> BTreeMap<String, Participant> {
		let mut known = self.participants();
		for source in collection.sources().values() {
			if let Some((identity, _)) = self.guest_of(source) {
				known.entry(identity.to_string()).or_default();
			}
		}
		known
	}

	/// Make a join link for the guest called `name`, replacing any earlier one.
	/// An earlier link keeps working until it expires: a signed token cannot be
	/// taken back.
	pub fn invite(&self, name: &str) -> anyhow::Result<Invite> {
		let name = name.trim();
		anyhow::ensure!(
			!name.contains(['/', '\\']),
			"a guest's name is one path segment, without `/` or `\\`"
		);
		anyhow::ensure!(
			BroadcastPath::new(format!("guests/{name}/camera.hang")).is_ok(),
			"a guest's name cannot contain /, \\, ?, #, *, or control characters, or make an invalid broadcast path"
		);
		// The room's announcements hide a path segment starting with `.`, so the
		// studio would never see this guest join.
		anyhow::ensure!(!name.starts_with('.'), "a guest's name cannot start with `.`");
		let mut participants = self.participants.lock().unwrap();
		// A link the room joined next would never renew.
		anyhow::ensure!(!self.left.load(Ordering::SeqCst), LEFT);
		let removed = participants.get(name).is_some_and(|participant| participant.removed);
		let generation = participants.get(name).map_or(0, |participant| participant.generation);
		// Refused before anything changes, as a name that cannot be a guest.
		let generation = generation
			.checked_add(u64::from(removed))
			.context("guest generation exhausted")?;
		let (token, expires) = self.sign(name, generation)?;
		// A new link lets a removed guest back in, under a new generation, so a
		// token from before the removal cannot read the renewals.
		if !participants.get(name).is_some_and(|participant| participant.invited) {
			self.change(&mut participants, name, |participant| {
				participant.invited = true;
				participant.removed = false;
				participant.generation = generation;
			})?;
		}
		let link = self.link(name, &token, generation);
		let invite = Invite { link, expires };
		drop(participants);
		Ok(invite)
	}

	/// The join page with the room's relay, `name`, its `token`, and its
	/// `generation` in the fragment, which the browser never sends to a server.
	fn link(&self, name: &str, token: &str, generation: u64) -> Url {
		let mut page = self.page.clone();
		let fragment = url::form_urlencoded::Serializer::new(String::new())
			.append_pair("url", self.url.as_str())
			.append_pair("name", name)
			.append_pair("jwt", token)
			.append_pair("generation", &generation.to_string())
			.finish();
		page.set_fragment(Some(&fragment));
		page
	}

	/// Stop renewing the token of the guest called `identity`, across restarts,
	/// until the host makes them a new link.
	pub fn stop_renewing(&self, identity: &str) -> anyhow::Result<()> {
		let mut participants = self.participants.lock().unwrap();
		if !participants
			.get(identity)
			.is_some_and(|participant| participant.removed)
		{
			self.change(&mut participants, identity, |participant| {
				participant.removed = true;
				participant.invited = false;
			})?;
		}
		drop(participants);
		Ok(())
	}

	/// Where `identity`'s renewals in `generation` are published, in the room.
	fn renewal_path(identity: &str, generation: u64) -> anyhow::Result<Path> {
		Ok(Path::new(&format!("{RENEW}/{identity}/{generation}"))?)
	}

	/// Where `identity`'s return feed in `generation` is published, in the room.
	pub fn feed_path(identity: &str, generation: u64) -> anyhow::Result<Path> {
		Ok(Path::new(&format!("{RETURN}/{identity}/{generation}"))?)
	}

	/// What the studio's session in the room publishes, once it dials.
	pub fn origin(&self) -> Option<&moq_net::origin::Producer> {
		self.origin.get()
	}

	/// A token for `identity`, and when it expires. It publishes under
	/// `<identity>/` but subscribes only to its own renewals and return feed, and the
	/// program that feed shows, so no guest reads another's.
	fn sign(&self, identity: &str, generation: u64) -> anyhow::Result<(String, kio::clock::Wall)> {
		let invalid = || format!("cannot invite `{identity}`");
		let renewals = Self::renewal_path(identity, generation).with_context(invalid)?;
		let feed = Self::feed_path(identity, generation).with_context(invalid)?;
		anyhow::ensure!(!identity.is_empty(), "a guest's name cannot be empty");
		let claims = moq_auth::Claims::default()
			.with_root(self.root.as_str())
			.with_publish([identity.parse::<moq_auth::Prefix>().with_context(invalid)?])
			.with_subscribe([
				renewals.as_str().parse::<moq_auth::Prefix>()?,
				feed.as_str().parse::<moq_auth::Prefix>()?,
				PROGRAM.parse::<moq_auth::Prefix>()?,
			]);
		self.sign_claims(claims)
			.context("the room key cannot sign a guest's token")
	}

	/// A token for the studio's own session in the room, which publishes the
	/// renewals, the return feeds, and the program they show.
	fn sign_session(&self) -> anyhow::Result<(String, kio::clock::Wall)> {
		let claims = moq_auth::Claims::default().with_root(self.root.as_str()).with_publish([
			RENEW.parse::<moq_auth::Prefix>()?,
			RETURN.parse::<moq_auth::Prefix>()?,
			PROGRAM.parse::<moq_auth::Prefix>()?,
		]);
		self.sign_claims(claims)
			.context("the room key cannot sign the studio's own session in the room")
	}

	/// Sign `claims` to expire no sooner than one `--guest-expiry` from now.
	fn sign_claims(&self, claims: moq_auth::Claims) -> anyhow::Result<(String, kio::clock::Wall)> {
		// Whole seconds, as the token carries them: issued rounded down and
		// expiring rounded up, so a renewal every half expiry always comes first.
		let now = kio::clock::wall().saturating_duration_since(kio::clock::Wall::UNIX_EPOCH);
		let issued = kio::clock::Wall::UNIX_EPOCH + Duration::from_secs(now.as_secs());
		let end = now.checked_add(self.expiry).context("guest expiry is too long")?;
		let seconds = end
			.as_secs()
			.checked_add(u64::from(end.subsec_nanos() > 0))
			.context("guest expiry is too long")?;
		let expires = kio::clock::Wall::UNIX_EPOCH
			.checked_add(Duration::from_secs(seconds))
			.context("guest expiry is too long")?;
		let token = self.key.sign(&claims.with_issued(issued).with_expires(expires))?;
		Ok((token, expires))
	}

	/// The guests whose tokens are renewed, and in which generation.
	pub fn renewed(&self) -> Vec<(String, u64)> {
		let participants = self.participants.lock().unwrap();
		let renewed = participants.iter().filter(|(_, participant)| participant.renewed());
		renewed
			.map(|(identity, participant)| (identity.clone(), participant.generation))
			.collect()
	}

	/// A relay announcement alone cannot allocate decoders, mint credentials
	/// or start an encoder. Only a producer can authorize a guest name.
	pub fn expects(&self, path: &Path) -> bool {
		guest(path).is_some_and(|(identity, _)| self.participants.lock().unwrap().contains_key(identity.as_str()))
	}

	/// Record that the broadcast at `path` in the room went online or offline,
	/// returning the source to add for it, if the collection lacks one. Its
	/// name is one `history` never edited, so the source can be added outside it.
	///
	/// Every guest is tracked, including one invited before this session whose
	/// link still works, so a restart finds the guests already connected.
	pub(crate) fn observe(
		&self,
		path: &Path,
		online: bool,
		collection: &Collection,
		history: &History,
	) -> Option<(String, Source)> {
		let Some((identity, kind)) = guest(path) else {
			tracing::debug!(%path, "ignoring a broadcast that is not a guest's camera or screen");
			return None;
		};
		let source = match self.path.join(path) {
			Ok(source) => source.to_string(),
			Err(_) => {
				tracing::warn!(%path, "ignoring a guest broadcast with an invalid path");
				return None;
			}
		};
		let source = match BroadcastPath::new(&source) {
			Ok(source) => source,
			Err(_) => {
				tracing::warn!(%path, "ignoring a guest broadcast with an invalid path");
				return None;
			}
		};
		let existing = collection
			.sources()
			.values()
			.any(|existing| matches!(existing, Source::Broadcast { path } if path == &source));

		let identity = identity.to_string();
		let mut participants = self.participants.lock().unwrap();
		let participant = participants.entry(identity.clone()).or_default();
		match kind {
			Kind::Camera => participant.camera = online,
			Kind::Screen => participant.screen = online,
		}
		drop(participants);
		if !online || existing {
			return None;
		}

		let base = match kind {
			Kind::Camera => identity,
			Kind::Screen => format!("{identity} screen"),
		};
		Some((
			history.unused_name(collection, &base),
			Source::Broadcast { path: source },
		))
	}

	/// Off-air, disconnected sources whose previous Hear choice expires
	/// at startup or on a fresh invitation. A reconnect retains its mix.
	pub fn staged(
		&self,
		collection: &Collection,
		program: &BTreeSet<String>,
		invite: Option<&str>,
	) -> BTreeSet<String> {
		let participants = self.participants.lock().unwrap();
		let mut staged = BTreeSet::new();
		for (name, source) in collection.sources() {
			let Some((identity, kind)) = self.guest_of(source) else {
				continue;
			};
			if program.contains(name) || invite.is_some_and(|invited| invited != identity.as_str()) {
				continue;
			}
			if !participants
				.get(identity.as_str())
				.is_some_and(|participant| match kind {
					Kind::Camera => participant.camera,
					Kind::Screen => participant.screen,
				}) {
				staged.insert(name.clone());
			}
		}
		staged
	}

	pub fn belongs_to(&self, source: &Source, name: &str) -> bool {
		self.guest_of(source)
			.is_some_and(|(identity, _)| identity.as_str() == name)
	}

	pub fn check_revoked(&self, collection: &Collection) -> anyhow::Result<()> {
		let participants = self.participants.lock().unwrap();
		let revoked = |source: &Source| {
			self.guest_of(source)
				.is_some_and(|(identity, _)| participants.get(identity.as_str()).is_some_and(|guest| guest.removed))
		};
		for (name, source) in collection.sources() {
			if revoked(source) {
				let active = collection.audio().get(name).is_some_and(|audio| audio.heard())
					|| collection
						.layers()
						.any(|(_, items)| items.iter().any(|item| item.source == *name));
				if active {
					return Err(RevokedGuest.into());
				}
			}
		}
		Ok(())
	}

	/// Remove this guest from every layer and clear their program audio
	/// without changing their mute. Returns whether that changed anything.
	pub fn take_off(&self, draft: &mut Draft, identity: &str) -> Result<bool, moq_scene::Error> {
		let before = draft.collection()?;
		let sources = self.sources_of(&before, identity);
		let ours = |name: &str| sources.iter().any(|source| source == name);
		let shows = |item: &Item| ours(&item.source);

		let placed: Vec<(Layer, usize)> = before
			.layers()
			.flat_map(|(layer, items)| {
				let at = items.iter().enumerate().filter(|(_, item)| shows(item));
				at.map(move |(index, _)| (layer.clone(), index)).collect::<Vec<_>>()
			})
			.collect();
		// Back to front, so each index still names the item found.
		let mut changed = !placed.is_empty();
		for (layer, index) in placed.into_iter().rev() {
			draft.remove_item(&layer, index)?;
		}

		for name in sources {
			if let Some(audio) = before.audio().get(&name).filter(|audio| audio.heard()) {
				draft.set_audio(&name, Some(audio.clone().with_heard(false)))?;
				changed = true;
			}
		}
		Ok(changed)
	}

	/// The sources in `collection` that show the guest called `identity`.
	pub fn sources_of(&self, collection: &Collection, identity: &str) -> Vec<String> {
		self.guest_sources(collection, identity)
			.map(|(name, _)| name.clone())
			.collect()
	}

	/// The sources in `collection` playing the camera of the guest called
	/// `identity`, whose sound is their microphone.
	pub fn voices<'a>(&self, collection: &'a Collection, identity: &str) -> impl Iterator<Item = &'a str> {
		self.guest_sources(collection, identity)
			.filter(|(_, kind)| *kind == Kind::Camera)
			.map(|(name, _)| name.as_str())
	}

	/// The sources in `collection` playing the screenshare of the guest called
	/// `identity`.
	pub fn screens<'a>(&self, collection: &'a Collection, identity: &str) -> impl Iterator<Item = &'a str> {
		self.guest_sources(collection, identity)
			.filter(|(_, kind)| *kind == Kind::Screen)
			.map(|(name, _)| name.as_str())
	}

	/// The sources in `collection` that show the guest called `identity`, with
	/// which of their broadcasts each plays.
	fn guest_sources<'a>(
		&self,
		collection: &'a Collection,
		identity: &str,
	) -> impl Iterator<Item = (&'a String, Kind)> {
		collection.sources().iter().filter_map(move |(name, source)| {
			let (guest, kind) = self.guest_of(source)?;
			(guest.as_str() == identity).then_some((name, kind))
		})
	}

	/// The guest `source` plays, and which of their broadcasts.
	fn guest_of(&self, source: &Source) -> Option<(Path, Kind)> {
		guest_in(&self.path, source)
	}
}

/// The guest `source` plays in the room at `room`, and which of their
/// broadcasts.
fn guest_in(room: &Path, source: &Source) -> Option<(Path, Kind)> {
	let Source::Broadcast { path } = source else {
		return None;
	};
	guest(&Path::new(path.as_ref()).ok()?.strip_prefix(room)?)
}

/// Whether a browser can open the camera on this join page.
pub fn join_page_is_secure(page: &Url) -> bool {
	page.scheme() == "https" || (page.scheme() == "http" && loopback(page))
}

/// Whether `url` names this machine, so a browser treats an `http://` page
/// there as secure.
fn loopback(url: &Url) -> bool {
	match url.host() {
		Some(url::Host::Domain(host)) => host == "localhost" || host.ends_with(".localhost"),
		Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
		Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
		None => false,
	}
}

/// Whether a browser on an `https://` page may reach `url` over `http://`:
/// this machine, or, after a local network prompt, a private address or a
/// `.local` name. Anything else is mixed content it blocks.
pub(crate) fn local(url: &Url) -> bool {
	loopback(url)
		|| match url.host() {
			Some(url::Host::Domain(host)) => host.ends_with(".local"),
			Some(url::Host::Ipv4(ip)) => ip.is_private() || ip.is_link_local(),
			Some(url::Host::Ipv6(ip)) => ip.is_unique_local() || ip.is_unicast_link_local(),
			None => false,
		}
}

/// Refuse a key that could sign beyond `room`: one with no scope, or a scope
/// granting any path outside it.
fn check_scope(key: &moq_auth::Key, room: &Path) -> anyhow::Result<()> {
	let Some(scope) = &key.scope else {
		anyhow::bail!(
			"the room key is unscoped, so it could sign for anywhere on the relay; \
			 generate one with `moq auth generate --root {room} --publish '' --subscribe ''`"
		);
	};
	let inside: moq_auth::Prefixes = room.as_str().parse::<moq_auth::Prefix>()?.into();
	let confined =
		|patterns: &moq_auth::Prefixes| patterns.rooted(&scope.root).is_ok_and(|rooted| inside.covers(&rooted));
	anyhow::ensure!(
		confined(&scope.publish) && confined(&scope.subscribe) && confined(&scope.push) && confined(&scope.listen),
		"the room key's scope reaches outside the room `{room}`; generate one with \
		 `moq auth generate --root {room} --publish '' --subscribe ''`"
	);
	Ok(())
}

/// A room with its session for renewing guest tokens.
pub struct Joining {
	pub(crate) room: Arc<Room>,
	pub(crate) renewal: Renewal,
	pub(crate) runtime: tokio::runtime::Handle,
}

impl Joining {
	#[cfg(all(test, feature = "openh264"))]
	pub(crate) fn with_renewal_period(mut self, period: Duration) -> Self {
		self.renewal.timer = Renewal::interval(period);
		self
	}

	/// The room `config` describes on the relay at `connect`, with its session
	/// dialed by `client`'s settings, or `None` without a room.
	pub fn connect(
		config: &Config,
		connect: Option<&Url>,
		client: &moq_tokio::connect::Config,
		quic: moq_tokio::quic::Config,
	) -> anyhow::Result<Option<Self>> {
		let Some(room) = config.load(connect)? else {
			return Ok(None);
		};
		let room = Arc::new(room);
		let renewal = Renewal::connect(room.clone(), client, quic)?;
		Ok(Some(Self {
			room,
			renewal,
			runtime: tokio::runtime::Handle::current(),
		}))
	}
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Guest {
	pub generation: u64,
	pub invited: bool,
	pub camera: bool,
	pub screen: bool,
	pub removed: bool,
	pub renewal: &'static str,
}

pub type Roster = BTreeMap<String, Guest>;

/// The studio's own session in the room, which publishes each renewed guest's
/// tokens, and renews its own.
pub struct Renewal {
	renewals: Renewals,
	timer: kio::clock::Interval,
	connection: tokio::sync::watch::Receiver<moq_tokio::Connecting>,
	redial: tokio::task::JoinHandle<()>,
}

impl Drop for Renewal {
	fn drop(&mut self) {
		self.redial.abort();
	}
}

impl Renewal {
	/// Dial `room`'s relay with `client`'s settings but none of its credentials,
	/// as a session the room key signs for. It offers only moq-lite-07, the
	/// version that renews a token without reconnecting.
	pub fn connect(
		room: Arc<Room>,
		client: &moq_tokio::connect::Config,
		quic: moq_tokio::quic::Config,
	) -> anyhow::Result<Self> {
		let mut client = client.clone();
		// The main connection's socket, if `--connect-bind` fixed its port.
		anyhow::ensure!(
			client.bind.is_none_or(|bind| bind.port() == 0),
			"guests cannot share a fixed --connect-bind port with the studio's session in the room; leave the port 0"
		);
		// The studio's own credentials stay on its own connection: this session
		// holds only what the room key signs, as a guest does.
		client.tls.cert = None;
		client.tls.key = None;
		client.tls.identity = None;
		client.version = vec![LITE_07.parse().map_err(anyhow::Error::msg)?];
		let origin = moq_tokio::origin::spawn();
		let client = client
			.init(quic)
			.context("cannot set up the studio's session in the room")?
			.with_publisher(&origin);
		let (tx, connection) = tokio::sync::watch::channel(Self::dial(&room, &client)?);
		let redial = tokio::spawn(Self::follow(room.clone(), client, tx));
		let _ = room.origin.set(origin.clone());
		let timer = Self::timer(&room);
		let renewals = Renewals::new(room, origin);
		Ok(Self {
			renewals,
			connection,
			redial,
			timer,
		})
	}

	fn timer(room: &Room) -> kio::clock::Interval {
		Self::interval(room.expiry / 2)
	}

	fn interval(period: Duration) -> kio::clock::Interval {
		let mut timer = kio::clock::interval_at(kio::clock::now().saturating_add(period), period);
		timer.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
		timer
	}

	fn dial(room: &Room, client: &moq_tokio::Client) -> anyhow::Result<moq_tokio::Connecting> {
		let (token, _) = room.sign_session()?;
		Ok(client
			.clone()
			.with_credentials(vec![token.try_into()?])
			.connect(room.url.clone()))
	}

	/// Established sessions handle their own reconnects. A failed first
	/// dial (e.g. before the auth server trusts a generated key) is terminal.
	/// Keep the origin and its routes, but sign anew on each fresh dial.
	async fn follow(room: Arc<Room>, client: moq_tokio::Client, tx: tokio::sync::watch::Sender<moq_tokio::Connecting>) {
		let mut retry = crate::retry::Retry::default();
		loop {
			let started = kio::clock::now();
			let connecting = tx.borrow().clone();
			let result = match connecting.await {
				Ok(connection) => connection.closed().await,
				Err(error) => Err(error),
			};
			let reason = result.err().map_or_else(
				|| "closed by relay".into(),
				|error| explain_renewal_failure(error.to_string()),
			);
			tracing::warn!(reason = %crate::api::redact_text(&reason), "guest room unavailable, redialing");
			retry.wait(started).await;
			match Self::dial(&room, &client) {
				Ok(next) => {
					drop(tx.send_replace(next));
				}
				Err(error) => {
					tracing::error!(%error, "cannot sign the room session");
					return;
				}
			}
		}
	}

	/// No JWT, signing material, or invite URL enters a state snapshot.
	pub fn roster(&self) -> Roster {
		use moq_tokio::connection::Phase;
		let phase = self.connection.borrow().monitor().state().phase;
		let participants = self.renewals.room.participants.lock().unwrap();
		participants
			.iter()
			.map(|(name, participant)| {
				let renewal = if participant.removed {
					"revoked"
				} else {
					match phase {
						Phase::Connected { .. } | Phase::Migrating { .. } => {
							if !participant.camera {
								"idle"
							} else if self.renewals.tracks.get(name).is_some_and(|track| track.healthy) {
								"active"
							} else {
								"failed"
							}
						}
						Phase::Connecting { failure: None, .. } => "connecting",
						_ => "failed",
					}
				};
				(
					name.clone(),
					Guest {
						generation: participant.generation,
						invited: participant.invited,
						camera: participant.camera,
						screen: participant.screen,
						removed: participant.removed,
						renewal,
					},
				)
			})
			.collect()
	}

	pub fn sync(&mut self) {
		self.renewals.sync();
	}

	pub async fn tick(&mut self) {
		self.timer.tick().await;
	}

	pub fn renew(&mut self) {
		match self
			.renewals
			.room
			.sign_session()
			.and_then(|(token, _)| Ok(token.try_into()?))
		{
			Ok(token) => self.connection.borrow().tokens().set(vec![token]),
			Err(err) => tracing::error!(
				error = format!("{err:#}"),
				"cannot renew the studio's session in the room"
			),
		}
		self.renewals.renew();
	}
}

/// The moq-lite version that carries a token on a live session.
const LITE_07: &str = "moq-lite-07";

fn explain_renewal_failure(failure: String) -> String {
	let lower = failure.to_ascii_lowercase();
	if lower.contains("version negotiation")
		|| lower.contains("unsupported version")
		|| lower.contains("unsupported versions")
		|| lower.contains("unknown alpn")
		|| lower.contains("no supported protocol")
		|| lower.contains("upgrade refused with http 400")
		|| lower.contains("alpn")
	{
		format!(
			"{failure}. The relay does not support guest token renewal yet. Enable `--listen-version {LITE_07}` on the relay."
		)
	} else {
		failure
	}
}

/// Each renewed guest's token track, in the origin the studio's session in the
/// room publishes.
struct Renewals {
	room: Arc<Room>,
	origin: moq_net::origin::Producer,
	tracks: BTreeMap<String, Renewed>,
}

/// One guest's token track, ended when dropped.
struct Renewed {
	healthy: bool,
	generation: u64,
	publication: moq_net::origin::Route,
	track: moq_net::track::Producer,
	/// The key of the next token's group, since the token track has no timescale.
	next: u64,
}

impl Drop for Renewed {
	fn drop(&mut self) {
		let _ = self.track.clone().finish();
		self.publication.broadcast().close();
	}
}

impl Renewals {
	fn new(room: Arc<Room>, origin: moq_net::origin::Producer) -> Self {
		Self {
			room,
			origin,
			tracks: BTreeMap::new(),
		}
	}

	/// Publish a token to each guest who is newly renewed, and end the tracks
	/// of those who are not anymore.
	fn sync(&mut self) {
		let renewed = self.room.renewed();
		self.tracks
			.retain(|identity, track| renewed.contains(&(identity.clone(), track.generation)));
		for (identity, generation) in renewed {
			if self.tracks.contains_key(&identity) {
				continue;
			}
			match self.publish(&identity, generation) {
				Ok(track) => {
					self.tracks.insert(identity, track);
				}
				Err(err) => tracing::error!(%identity, error = format!("{err:#}"), "cannot renew a guest's token"),
			}
		}
	}

	/// The token track for `identity` in `generation`, holding a fresh token.
	fn publish(&self, identity: &str, generation: u64) -> anyhow::Result<Renewed> {
		let publication = self.origin.route(
			Room::renewal_path(identity, generation)?,
			moq_net::origin::RouteOptions::hidden(),
		)?;
		let track = publication
			.broadcast()
			.create_track(TOKEN_TRACK, None)
			.ok_or(moq_net::Error::Duplicate)?;
		let mut renewed = Renewed {
			healthy: true,
			generation,
			publication,
			track,
			next: 0,
		};
		self.write(identity, &mut renewed)?;
		renewed.publication.announce()?;
		Ok(renewed)
	}

	/// A fresh token for every renewed guest.
	fn renew(&mut self) {
		let mut tracks = std::mem::take(&mut self.tracks);
		for (identity, renewed) in &mut tracks {
			let result = self.write(identity, renewed);
			renewed.healthy = result.is_ok();
			if let Err(err) = result {
				tracing::error!(%identity, error = format!("{err:#}"), "cannot renew a guest's token");
			}
		}
		self.tracks = tracks;
	}

	fn write(&self, identity: &str, renewed: &mut Renewed) -> anyhow::Result<()> {
		let (token, _) = self.room.sign(identity, renewed.generation)?;
		renewed
			.track
			.append_group(moq_net::frame::Frame::new(
				moq_net::Timestamp::unscaled(renewed.next),
				token,
			))?
			.finish_at(renewed.next + 1)?;
		renewed.next += 1;
		Ok(())
	}
}

#[cfg(test)]
mod property;

#[cfg(test)]
pub(crate) mod tests {
	use super::*;

	pub(crate) const EXPIRY: Duration = Duration::from_secs(3600);

	pub(crate) fn key(root: &str, publish: &[&str], subscribe: &[&str]) -> moq_auth::Key {
		let patterns =
			|texts: &[&str]| -> moq_auth::Prefixes { texts.iter().map(|text| text.parse().unwrap()).collect() };
		moq_auth::Key::generate(moq_auth::Algorithm::ES256, Some(moq_auth::KeyId::random()))
			.unwrap()
			.with_scope(moq_auth::Scope::new(root, patterns(publish), patterns(subscribe)))
			.unwrap()
	}

	fn room(connect: &str, key: moq_auth::Key) -> anyhow::Result<Room> {
		let page = Url::parse("https://studio.example/join/").unwrap();
		Room::new(&Url::parse(connect).unwrap(), "guests", key, page, EXPIRY)
	}

	fn fragment(link: &Url) -> BTreeMap<String, String> {
		url::form_urlencoded::parse(link.fragment().unwrap().as_bytes())
			.into_owned()
			.collect()
	}

	#[tokio::test(start_paused = true)]
	async fn generated_room_keys_are_scoped_private_and_never_overwrite_another_show() {
		let dir = tempfile::tempdir().unwrap();
		let relay = Url::parse("https://relay.example/show").unwrap();
		let generated = |show: &str, relay: &Url| {
			let mut config = Config {
				room: Some("guests".into()),
				..Default::default()
			};
			config.prepare(Some(relay), Some(&dir.path().join(show)), None).unwrap();
			config.room_key.unwrap()
		};
		let first = generated("one.toml", &relay);
		let second = generated("two.toml", &relay);
		assert_ne!(first, second);
		let before = std::fs::read(&first).unwrap();
		assert_eq!(std::fs::read(generated("one.toml", &relay)).unwrap(), before);
		let key = moq_auth::Key::from_file(&first).unwrap();
		assert_eq!(key.algorithm, moq_auth::Algorithm::ES256);
		let root = Path::new("show/guests").unwrap();
		check_scope(&key, &root).unwrap();
		assert!(key.public().is_ok());
		assert!(moq_auth::Key::from_file(&second).is_ok());
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			assert_eq!(std::fs::metadata(&first).unwrap().permissions().mode() & 0o777, 0o600);
			assert_eq!(
				std::fs::metadata(first.parent().unwrap()).unwrap().permissions().mode() & 0o777,
				0o700
			);
		}
		let root_relay = Url::parse("https://relay.example").unwrap();
		let root_key = generated("root.toml", &root_relay);
		let root_key = moq_auth::Key::from_file(root_key).unwrap();
		check_scope(&root_key, &Path::new("guests").unwrap()).unwrap();
	}

	#[cfg(unix)]
	#[test]
	fn room_key_symlink_into_web_directory_is_rejected_before_generation() {
		let dir = tempfile::tempdir().unwrap();
		let web = dir.path().join("web");
		std::fs::create_dir(&web).unwrap();
		let target = web.join("room.jwk");
		let link = dir.path().join("room-link.jwk");
		std::os::unix::fs::symlink(&target, &link).unwrap();
		let mut config = Config {
			room: Some("guests".into()),
			room_key: Some(link),
			..Default::default()
		};
		let error = config
			.prepare(
				Some(&Url::parse("https://relay.example/show").unwrap()),
				None,
				Some(&web),
			)
			.unwrap_err()
			.to_string();
		assert!(error.contains("--room-key"), "{error}");
	}

	#[tokio::test(start_paused = true)]
	async fn carrying_removals_after_leaving_keeps_the_latest_guest_state() {
		let dir = tempfile::tempdir().unwrap();
		let old_key = dir.path().join("old.jwk");
		let new_key = dir.path().join("new.jwk");
		let old = key("guests", &[""], &[""]);
		let new = key("guests", &[""], &[""]);
		old.to_file(&old_key).unwrap();
		new.to_file(&new_key).unwrap();
		let sidecar = old_key.with_extension("guests.toml");
		let active_room = room("https://relay.example", old)
			.unwrap()
			.remember(sidecar.clone())
			.unwrap();
		active_room.stop_renewing("alice").unwrap();
		active_room.leave();
		active_room.carry_removals_to(&new_key).unwrap();

		let reloaded = room("https://relay.example", new)
			.unwrap()
			.remember(new_key.with_extension("guests.toml"))
			.unwrap();
		assert!(reloaded.participants()["alice"].removed);
	}

	#[test]
	fn renewal_version_mismatch_names_the_relay_flag() {
		let message = explain_renewal_failure("ALPN protocol version negotiation failed".into());
		assert!(message.contains("guest token renewal"));
		assert!(message.contains("--listen-version moq-lite-07"));
		assert!(explain_renewal_failure("unsupported versions".into()).contains("guest token renewal"));
		assert!(explain_renewal_failure("upgrade refused with HTTP 400".into()).contains("guest token renewal"));
		assert_eq!(
			explain_renewal_failure("connection refused".into()),
			"connection refused"
		);
	}

	#[tokio::test(start_paused = true)]
	async fn the_guest_flags_come_together_and_need_a_relay() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("room.jwk");
		key("show/guests", &[""], &[""]).to_file(&path).unwrap();
		let connect = Url::parse("https://relay.example/show").unwrap();
		let config = |room: bool, key: bool, page: bool| Config {
			room: room.then(|| "guests".into()),
			room_key: key.then(|| path.clone()),
			join_page: page.then(|| Url::parse("https://studio.example/join/").unwrap()),
			guest_expiry: Some(EXPIRY.into()),
		};

		assert!(config(false, false, false).load(Some(&connect)).unwrap().is_none());
		for partial in [
			config(true, false, true),
			config(false, true, true),
			config(false, false, true),
		] {
			let err = partial.load(Some(&connect)).err().unwrap();
			assert!(err.to_string().contains("need both"), "{err}");
		}
		let err = config(true, true, true).load(None).err().unwrap();
		assert!(err.to_string().contains("relay"), "{err}");
		let room = config(true, true, true).load(Some(&connect)).unwrap().unwrap();
		assert_eq!(room.path().as_str(), "guests");
		let link = room.invite("alice").unwrap().link;
		assert!(link.as_str().starts_with("https://studio.example/join/#"), "{link}");

		let room = config(true, true, false).load(Some(&connect)).unwrap().unwrap();
		let link = room.invite("alice").unwrap().link;
		assert!(link.as_str().starts_with(JOIN_PAGE), "{link}");
	}

	#[test]
	fn refuses_a_key_that_reaches_outside_the_room() {
		let unscoped = moq_auth::Key::generate(moq_auth::Algorithm::ES256, None).unwrap();
		let err = room("https://relay.example/show", unscoped).err().unwrap();
		assert!(err.to_string().contains("unscoped"), "{err}");

		// The whole relay, the show around the room, and a sibling room.
		for (root, pattern) in [("", ""), ("show", ""), ("show/other", ""), ("", "show")] {
			let err = room("https://relay.example/show", key(root, &[pattern], &[pattern]))
				.err()
				.unwrap();
			assert!(err.to_string().contains("outside the room"), "{root} {pattern}: {err}");
		}

		for (role, scope) in [
			(
				"push",
				moq_auth::Scope::new(
					"show",
					"guests".parse::<moq_auth::Prefix>().unwrap(),
					"guests".parse::<moq_auth::Prefix>().unwrap(),
				)
				.with_push("other".parse::<moq_auth::Prefix>().unwrap()),
			),
			(
				"listen",
				moq_auth::Scope::new(
					"show",
					"guests".parse::<moq_auth::Prefix>().unwrap(),
					"guests".parse::<moq_auth::Prefix>().unwrap(),
				)
				.with_listen("other".parse::<moq_auth::Prefix>().unwrap()),
			),
		] {
			let key = moq_auth::Key::generate(moq_auth::Algorithm::ES256, None)
				.unwrap()
				.with_scope(scope)
				.unwrap();
			let err = room("https://relay.example/show", key).err().unwrap();
			assert!(err.to_string().contains("outside the room"), "{role}: {err}");
		}
	}

	#[tokio::test(start_paused = true)]
	async fn accepts_a_key_scoped_to_the_room_however_it_is_spelled() {
		room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		room(
			"https://relay.example/show",
			key("", &["show/guests"], &["show/guests"]),
		)
		.unwrap();
		room("https://relay.example/", key("guests", &[""], &[""])).unwrap();
	}

	#[tokio::test(start_paused = true)]
	async fn refuses_a_key_too_narrow_to_sign_for_guests() {
		let err = room("https://relay.example/show", key("show/guests/alice", &[""], &[""]))
			.err()
			.unwrap();
		assert!(err.to_string().contains("cannot sign"), "{err:#}");
	}

	#[test]
	fn refuses_a_room_a_url_would_spell_differently() {
		for room in ["guest room", "gäste"] {
			let key = key(&format!("show/{room}"), &[""], &[""]);
			let page = Url::parse("https://studio.example/join/").unwrap();
			let connect = Url::parse("https://relay.example/show").unwrap();
			let err = Room::new(&connect, room, key, page, EXPIRY).err().unwrap();
			assert!(
				err.to_string().contains("changes when written in a URL"),
				"{room}: {err}"
			);
		}
	}

	#[tokio::test(start_paused = true)]
	async fn refuses_a_relay_a_browser_cannot_dial() {
		let key = || key("show/guests", &[""], &[""]);
		for connect in [
			"moqt://relay.example/show",
			"http://relay.example/show",
			"http://8.8.8.8/show",
		] {
			let err = room(connect, key()).err().unwrap();
			assert!(err.to_string().contains("browser"), "{connect}: {err}");
		}
		for connect in [
			"http://localhost:4443/show",
			"http://127.0.0.1:4443/show",
			"http://[::1]:4443/show",
			"http://192.168.1.20:4443/show",
			"http://[fd00::20]:4443/show",
			"http://studio.local:4443/show",
		] {
			room(connect, key()).unwrap_or_else(|err| panic!("{connect}: {err}"));
		}
	}

	#[tokio::test(start_paused = true)]
	async fn refuses_a_join_page_that_cannot_open_the_camera() {
		let connect = Url::parse("https://relay.example/show").unwrap();
		let key = || key("show/guests", &[""], &[""]);
		for page in [
			"http://join.example/",
			"http://192.168.1.20/",
			"file:///join/index.html",
		] {
			let err = Room::new(&connect, "guests", key(), Url::parse(page).unwrap(), EXPIRY)
				.err()
				.unwrap();
			assert!(err.to_string().contains("secure page"), "{page}: {err}");
		}
		for page in ["http://localhost:5173/", "http://127.0.0.1:5173/"] {
			Room::new(&connect, "guests", key(), Url::parse(page).unwrap(), EXPIRY)
				.unwrap_or_else(|err| panic!("{page}: {err}"));
		}
	}

	#[test]
	fn refuses_an_expiry_too_short_to_renew() {
		let connect = Url::parse("https://relay.example/show").unwrap();
		let page = Url::parse("https://studio.example/join/").unwrap();
		for expiry in [
			Duration::ZERO,
			Duration::from_millis(500),
			MIN_EXPIRY - Duration::from_millis(1),
		] {
			let key = key("show/guests", &[""], &[""]);
			let err = Room::new(&connect, "guests", key, page.clone(), expiry).err().unwrap();
			assert!(err.to_string().contains("at least a minute"), "{expiry:?}: {err}");
		}
	}

	#[tokio::test(start_paused = true)]
	async fn the_room_session_only_publishes_guest_feeds_and_renewals() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let (token, _) = room.sign_session().unwrap();
		let claims = room.key.verify(&token).unwrap();
		assert_eq!(claims.root, "show/guests");
		let published = [".renew", ".return", ".program"].map(|path| path.parse().unwrap());
		assert_eq!(claims.publish.path, published.into_iter().collect());
		assert!(claims.subscribe.path.is_empty());
	}

	#[tokio::test(start_paused = true)]
	async fn a_link_carries_the_room_and_a_token_for_one_guest_in_its_fragment() {
		let key = key("show/guests", &[""], &[""]);
		let room = room(
			"https://user:pass@relay.example:4443/show?jwt=studio-secret",
			key.clone(),
		)
		.unwrap();
		let invite = room.invite(" alice ").unwrap();

		assert_eq!(invite.link.path(), "/join/");
		assert_eq!(
			invite.link.query(),
			None,
			"the token must stay out of what a server sees"
		);
		let fragment = fragment(&invite.link);
		assert_eq!(fragment["url"], "https://relay.example:4443/show/guests");
		assert_eq!(fragment["name"], "alice");
		assert_eq!(fragment["generation"], "0");

		let claims = key.verify(&fragment["jwt"]).unwrap();
		assert_eq!(claims.root, "show/guests");
		assert_eq!(claims.publish.path, ["alice".parse().unwrap()].into_iter().collect());
		assert_eq!(
			claims.subscribe.path,
			subscribes("alice", 0),
			"a guest reads only its own renewals and feed, and the program"
		);
		let (issued, expires) = (claims.issued.unwrap(), claims.expires.unwrap());
		let lifetime = expires.saturating_duration_since(issued);
		assert!(
			lifetime == EXPIRY || lifetime == EXPIRY + Duration::from_secs(1),
			"{lifetime:?}"
		);
		assert_eq!(invite.expires, expires);
		assert!(room.participants()["alice"].invited);
	}

	#[tokio::test(start_paused = true)]
	async fn refuses_a_name_that_is_not_one_literal_segment() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		for name in ["", "  ", "a/b", r"a\/b", "*", "al*ce", ".alice", "DJ #1", "camera?2"] {
			assert!(room.invite(name).is_err(), "`{name}` was accepted");
		}
		assert!(room.participants().is_empty());
	}

	#[tokio::test(start_paused = true)]
	async fn a_guest_becomes_a_source_once() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let mut collection = Collection::new();
		let history = History::new();
		let path = |text: &str| Path::new(text).unwrap();

		// Anything else under a guest's own path is not a guest.
		for other in [
			"alice/1/camera.hang",
			"alice/camera",
			"alice/mic.hang",
			"camera.hang",
			r"alice\/camera.hang",
		] {
			assert_eq!(room.observe(&path(other), true, &collection, &history), None, "{other}");
		}
		assert!(room.participants().is_empty());

		// Invited before this session, so the roster has no link for them.
		let (name, source) = room
			.observe(&path("alice/camera.hang"), true, &collection, &history)
			.unwrap();
		assert_eq!(name, "alice");
		assert_eq!(
			source,
			Source::Broadcast {
				path: "guests/alice/camera.hang".parse().unwrap()
			}
		);
		let mut draft = collection.draft("Add guest");
		draft.set_source(&name, Some(source)).unwrap();
		history
			.apply_outside(&mut collection, &draft.finish().unwrap())
			.unwrap();
		assert!(collection.audio().values().all(|audio| !audio.heard()), "not on air");
		assert_eq!(
			room.participants()["alice"],
			Participant {
				invited: false,
				camera: true,
				screen: false,
				removed: false,
				generation: 0,
			}
		);

		// The same broadcast again, after a restart or a reconnect, is the same source.
		assert_eq!(
			room.observe(&path("alice/camera.hang"), true, &collection, &history),
			None
		);

		// A source already named after the guest pushes the screen's name along.
		let mut draft = collection.draft("Set up test");
		draft
			.set_source(
				"alice screen",
				Some(Source::Color {
					color: moq_scene::Rgba([0, 0, 0, 255]),
				}),
			)
			.unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		let (name, _) = room
			.observe(&path("alice/screen.hang"), true, &collection, &history)
			.unwrap();
		assert_eq!(name, "alice screen 2");

		assert_eq!(
			room.observe(&path("alice/camera.hang"), false, &collection, &history),
			None
		);
		assert!(!room.participants()["alice"].camera);
		assert!(room.participants()["alice"].screen);
	}

	/// What a guest's token in `generation` subscribes to.
	fn subscribes(identity: &str, generation: u64) -> moq_auth::Prefixes {
		[
			format!(".renew/{identity}/{generation}"),
			format!(".return/{identity}/{generation}"),
			PROGRAM.to_string(),
		]
		.iter()
		.map(|pattern| pattern.parse().unwrap())
		.collect()
	}

	/// A token `key` signs for `claims` in the room `show/guests`.
	pub(crate) fn token(key: &moq_auth::Key, claims: moq_auth::Claims) -> String {
		key.sign(&claims.with_root("show/guests")).unwrap()
	}

	/// Put the public half of `key` in the auth server's directory `keys`.
	fn trust(keys: &std::path::Path, key: &moq_auth::Key) {
		let kid = key.kid.as_ref().unwrap().encode();
		key.public().unwrap().to_file(keys.join(format!("{kid}.jwk"))).unwrap();
	}

	/// A relay that verifies tokens signed by the operator's key or a room
	/// key scoped to `show/guests`, as `moq auth serve` does.
	pub(crate) struct Relay {
		/// Dials the relay, trusting the certificate it generated.
		pub settings: moq_tokio::connect::Config,
		/// The studio's `--connect` URL, whose token may subscribe to the show.
		pub connect: Url,
		/// The room key.
		pub key: moq_auth::Key,
		keys: tempfile::TempDir,
	}

	impl Relay {
		pub(crate) async fn start() -> Self {
			Self::start_public(Default::default()).await
		}

		/// [`start`](Self::start), also granting `public` to a session with no token.
		pub(crate) async fn start_public(public: moq_auth::Permissions) -> Self {
			kio::clock::host_time();
			moq_tokio::crypto::install_default();
			let keys = tempfile::tempdir().unwrap();
			let admin = moq_auth::Key::generate(moq_auth::Algorithm::ES256, Some(moq_auth::KeyId::random())).unwrap();
			let scoped = key("show/guests", &[""], &[""]);
			for key in [&admin, &scoped] {
				trust(keys.path(), key);
			}
			let mut policy = moq_auth::serve::Policy::default();
			policy.keys = Some(moq_auth::serve::Keys::Dir(keys.path().into()));
			policy.public = public;
			let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
			let auth = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
			let server = moq_auth::serve::Server::new(policy).unwrap();
			let listener = moq_relay::listener::Server::tcp(listener.into_std().unwrap()).without_source_limit();
			tokio::spawn(listener.serve(server.router()));

			let mut config = moq_relay::Config::default();
			config.drain_timeout = Some(Duration::ZERO.into());
			config.listen.bind = Some("127.0.0.1:0".parse().unwrap());
			config.listen.tls.generate = vec!["localhost".into()];
			config.auth.url = Some(auth);
			let relay = moq_relay::Relay::load(config).await.unwrap().with_signals(false);
			let addr = relay.quic_addr().unwrap();
			let ready = relay.ready();
			let _stop = relay.shutdown_trigger().clone();
			tokio::spawn(relay.run());
			ready.wait().await.unwrap();

			let mut settings = moq_tokio::connect::Config::default();
			// The relay's certificate is generated for this test alone.
			settings.tls.insecure = Some(true);
			let studio = moq_auth::Claims::default()
				.with_root("show")
				.with_publish(["program".parse::<moq_auth::Prefix>().unwrap()])
				.with_subscribe([moq_auth::Prefix::all()]);
			let mut connect = Url::parse(&format!("https://localhost:{}/show", addr.port())).unwrap();
			connect
				.query_pairs_mut()
				.append_pair("jwt", &admin.sign(&studio).unwrap());
			Self {
				settings,
				connect,
				key: scoped,
				keys,
			}
		}

		/// Accept tokens signed by `key` from now on.
		pub(crate) fn trust(&self, key: &moq_auth::Key) {
			trust(self.keys.path(), key);
		}

		/// The room's path on the relay, dialed with a token `key` signs for `claims` there.
		pub(crate) fn dial(&self, key: &moq_auth::Key, claims: moq_auth::Claims) -> Url {
			let mut url = self.connect.clone();
			url.set_path("/show/guests");
			url.query_pairs_mut().clear().append_pair("jwt", &token(key, claims));
			url
		}

		/// The room `guests`, its session in the room dialed and running.
		pub(crate) fn room(&self) -> (Arc<Room>, Renewal) {
			let page = Url::parse("https://studio.example/join/").unwrap();
			let room = Arc::new(Room::new(&self.connect, "guests", self.key.clone(), page, EXPIRY).unwrap());
			let renewal = Renewal::connect(room.clone(), &self.settings, Default::default()).unwrap();
			(room, renewal)
		}

		/// Dial as the join page does with `link`, publishing `publish` and
		/// reading into `read`: its token kept out of the URL, on the version
		/// that renews it in band.
		pub(crate) fn join(
			&self,
			link: &Url,
			publish: &moq_net::origin::Producer,
			read: &moq_net::origin::Producer,
		) -> moq_tokio::Connecting {
			let fragment = fragment(link);
			let mut page = self.settings.clone();
			page.version = vec![LITE_07.parse().unwrap()];
			page.init(Default::default())
				.unwrap()
				.with_credentials(vec![fragment["jwt"].clone().try_into().unwrap()])
				.with_publisher(publish)
				.with_subscriber(read.clone())
				.connect(Url::parse(&fragment["url"]).unwrap())
		}
	}

	/// A guest who opens the link reaches the relay with its token, and the
	/// studio's own connection sees its camera in the room. The studio's session
	/// in the room then hands the guest a fresh token, which the relay accepts in
	/// band, and which no other guest may read.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn a_guest_joins_and_renews_through_a_relay_that_verifies_tokens() {
		const TIMEOUT: Duration = Duration::from_secs(10);
		let relay = Relay::start().await;
		let client = relay.settings.clone().init(Default::default()).unwrap();

		let subscribe = moq_tokio::origin::spawn();
		let all = moq_auth::Prefix::all().into();
		let mut announced = subscribe.consume().scope("guests", &all).unwrap().announced();
		let _studio = client.with_subscriber(subscribe).connect(relay.connect.clone());

		let (room, mut renewal) = relay.room();
		// Another guest in the room, whose renewals alice must not read.
		room.observe(
			&Path::new("bob/camera.hang").unwrap(),
			true,
			&Collection::new(),
			&History::new(),
		);

		let guest = moq_tokio::origin::spawn();
		let _camera = guest.route("alice/camera.hang", Default::default()).unwrap();
		let renewals = moq_tokio::origin::spawn();
		let alice = relay.join(&room.invite("alice").unwrap().link, &guest, &renewals);

		let event = kio::clock::timeout(TIMEOUT, announced.next())
			.await
			.expect("the guest's camera reaches the studio")
			.expect("an announcement");
		let moq_net::announce::Event::Present(announce) = event else {
			panic!("{event:?} before the guest's camera");
		};
		assert_eq!(announce.prefix.as_str(), "alice/camera.hang");
		let (name, source) = room
			.observe(&announce.prefix, true, &Collection::new(), &History::new())
			.unwrap();
		assert_eq!(name, "alice");
		assert_eq!(
			source,
			Source::Broadcast {
				path: "guests/alice/camera.hang".parse().unwrap()
			}
		);

		renewal.sync();
		let token = kio::clock::timeout(TIMEOUT, next_token(&renewals.consume(), "alice", 0))
			.await
			.expect("the studio renews the guest")
			.expect("a token");
		alice.tokens().set(vec![token.try_into().unwrap()]);
		kio::clock::timeout(TIMEOUT, alice.tokens().answered())
			.await
			.expect("the relay answers the renewal")
			.expect("the relay accepts the renewed token in band");

		// Published before alice's, over the same session, so the relay holds it.
		let other = kio::clock::timeout(TIMEOUT, async {
			let broadcast = renewals.consume().request(Room::renewal_path("bob", 0)?, None).await?;
			read_token(broadcast).await
		})
		.await
		.expect("the relay answers");
		assert!(other.is_err(), "alice read bob's token");
	}

	/// The newest token published for `identity` in `origin`, once there is one.
	async fn next_token(origin: &moq_net::origin::Consumer, identity: &str, generation: u64) -> anyhow::Result<String> {
		let broadcast = origin
			.follow(Room::renewal_path(identity, generation)?, None)?
			.available()
			.await?
			.expect("the first change is an instance");
		read_token(broadcast).await
	}

	async fn read_token(broadcast: moq_net::broadcast::Consumer) -> anyhow::Result<String> {
		let mut track = broadcast.track(TOKEN_TRACK)?.subscribe(None).await?;
		let mut group = track.recv_group().await?.context("the track ended")?;
		let frame = group.read_frame().await?.context("the group is empty")?;
		Ok(String::from_utf8(frame.payload.to_vec())?)
	}

	#[tokio::test]
	async fn renewal_fires_every_half_expiry() {
		let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let mut timer = Renewal::timer(&room);
		let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
		for _ in 0..2 {
			let period = room.expiry / 2;
			clock.advance(period - Duration::from_nanos(1));
			assert!(timer.poll_tick(&mut cx).is_pending());
			clock.advance(Duration::from_nanos(1));
			assert_eq!(timer.poll_tick(&mut cx), std::task::Poll::Ready(kio::clock::now()));
		}
	}

	/// The tokens a renewed guest holds, as they read them: fresh while they are
	/// in the room, each at least `--guest-expiry` long, and none once the host
	/// removes them, until a new link.
	#[tokio::test]
	async fn a_guest_in_the_room_is_renewed_until_removed() {
		let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
		// Partway through a second, which the tokens round to.
		clock.advance(Duration::from_millis(750));
		let key = key("show/guests", &[""], &[""]);
		let room = Arc::new(room("https://relay.example/show", key.clone()).unwrap());
		let origin = moq_tokio::origin::spawn();
		let mut renewals = Renewals::new(room.clone(), origin.clone());
		let consumer = origin.consume();
		let path = |text: &str| Path::new(text).unwrap();
		let join = |online: bool| room.observe(&path("alice/camera.hang"), online, &Collection::new(), &History::new());

		// Invited, or sharing a screen without the page joined, is not in the room.
		room.invite("alice").unwrap();
		room.observe(&path("alice/screen.hang"), true, &Collection::new(), &History::new());
		renewals.sync();
		assert!(renewals.tracks.is_empty());

		join(true);
		renewals.sync();
		let first = key.verify(&next_token(&consumer, "alice", 0).await.unwrap()).unwrap();
		assert_eq!(first.root, "show/guests");
		assert_eq!(first.publish.path, ["alice".parse().unwrap()].into_iter().collect());
		// Each renewal comes half an expiry later, so a token must outlast that.
		let ahead = |claims: &moq_auth::Claims| claims.expires.unwrap().saturating_duration_since(kio::clock::wall());
		assert!(ahead(&first) >= EXPIRY, "{:?}", ahead(&first));

		clock.advance(EXPIRY / 2);
		assert!(ahead(&first) >= EXPIRY / 2, "renewed before the token expires");
		renewals.renew();
		let second = key.verify(&next_token(&consumer, "alice", 0).await.unwrap()).unwrap();
		assert!(ahead(&second) >= EXPIRY, "{:?}", ahead(&second));

		room.stop_renewing("alice").unwrap();
		assert!(room.participants()["alice"].removed);
		renewals.sync();
		assert!(renewals.tracks.is_empty(), "a removed guest's renewals end");

		// Let back in under a new generation, which a token from before cannot read.
		room.invite("alice").unwrap();
		renewals.sync();
		let back = key.verify(&next_token(&consumer, "alice", 1).await.unwrap()).unwrap();
		assert_eq!(back.subscribe.path, subscribes("alice", 1));
		let before = consumer.request(Room::renewal_path("alice", 0).unwrap(), None).await;
		assert!(before.is_err(), "the earlier generation is still renewed");

		join(false);
		renewals.sync();
		assert!(renewals.tracks.is_empty(), "a guest who left is not renewed");
	}

	/// A removed guest stays unrenewed when the studio restarts, whichever
	/// scene file it opens, until a new link, whose generation a restart keeps
	/// too: the state is the room key's, kept beside it.
	#[tokio::test(start_paused = true)]
	async fn a_removal_outlasts_a_restart() {
		let dir = tempfile::tempdir().unwrap();
		std::fs::create_dir(dir.path().join("keys")).unwrap();
		let path = dir.path().join("keys/room.jwk");
		key("show/guests", &[""], &[""]).to_file(&path).unwrap();
		let connect = Url::parse("https://relay.example/show").unwrap();
		let config = Config {
			room: Some("guests".into()),
			room_key: Some(path),
			join_page: None,
			guest_expiry: Some(EXPIRY.into()),
		};
		// Nothing the studio loads names the scene file, so another one sees the same state.
		let start = || config.load(Some(&connect)).unwrap().unwrap();
		let camera = Path::new("alice/camera.hang").unwrap();

		let room = start();
		assert!(!room.expects(&camera));
		room.invite("alice").unwrap();
		assert!(start().expects(&camera), "remember generation zero");
		room.stop_renewing("alice").unwrap();
		let file = dir.path().join("keys/room.guests.toml");
		assert!(file.exists());

		let room = start();
		room.observe(&camera, true, &Collection::new(), &History::new());
		assert!(room.participants()["alice"].removed);
		assert!(room.renewed().is_empty(), "a removed guest is renewed after a restart");
		room.invite("alice").unwrap();
		let alice = vec![("alice".to_string(), 1)];
		assert_eq!(room.renewed(), alice);

		let room = start();
		room.observe(&camera, true, &Collection::new(), &History::new());
		assert_eq!(room.renewed(), alice, "a new link is remembered too");
		room.invite("alice").unwrap();
		assert_eq!(
			room.renewed(),
			alice,
			"only letting a removed guest back in moves them on"
		);

		// A removal the file cannot hold is not made, so trying again saves it.
		std::fs::remove_file(&file).unwrap();
		std::fs::create_dir(&file).unwrap();
		assert!(room.stop_renewing("alice").is_err());
		assert_eq!(room.renewed(), alice);
		std::fs::remove_dir(&file).unwrap();
		room.stop_renewing("alice").unwrap();
		assert!(start().participants()["alice"].removed);
	}

	/// A guest joining is not the host's edit: what the host undid can still
	/// be redone, and undo never takes the guest out. A guest whose source the
	/// host removed comes back under a name of its own, so undoing the removal
	/// still applies.
	#[tokio::test(start_paused = true)]
	async fn a_guest_joining_keeps_what_the_host_can_undo_and_redo() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let path = |text: &str| Path::new(text).unwrap();
		let mut collection = Collection::new();
		let mut history = History::new();
		let join = |collection: &mut Collection, history: &History, guest: &str| {
			let (name, source) = room
				.observe(&path(&format!("{guest}/camera.hang")), true, collection, history)
				.unwrap();
			let mut draft = collection.draft("Add guest");
			draft.set_source(&name, Some(source)).unwrap();
			history.apply_outside(collection, &draft.finish().unwrap()).unwrap();
			name
		};
		let commit = |collection: &mut Collection, history: &mut History, draft: Draft| {
			let edit = draft.finish().unwrap();
			collection.apply(&edit).unwrap();
			history.record(edit, None);
		};

		assert_eq!(join(&mut collection, &history, "bob"), "bob");
		let mut draft = collection.draft("Remove bob");
		draft.remove_source("bob").unwrap();
		commit(&mut collection, &mut history, draft);
		let mut draft = collection.draft("Add a color");
		let black = Source::Color {
			color: moq_scene::Rgba([0, 0, 0, 255]),
		};
		draft.set_source("black", Some(black)).unwrap();
		commit(&mut collection, &mut history, draft);
		history.undo(&mut collection).unwrap();

		assert_eq!(join(&mut collection, &history, "alice"), "alice");
		assert_eq!(join(&mut collection, &history, "bob"), "bob 2");
		assert_eq!(history.entries().len(), 2);
		history.redo(&mut collection).unwrap();
		assert!(collection.sources().contains_key("black"));

		history.seek(&mut collection, 0).unwrap();
		for name in ["alice", "bob", "bob 2"] {
			assert!(collection.sources().contains_key(name), "{name}");
		}
	}

	/// Remove from scenes takes the guest off the program however they reach
	/// it, leaves everything else, and is one edit that undoes whole.
	#[tokio::test(start_paused = true)]
	async fn taking_a_guest_off_leaves_nothing_of_them_on_air() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let mut collection = Collection::new();
		let fill = moq_scene::Rect::fill(&collection.canvas());
		let gray = moq_scene::Filter::grayscale(1.0).unwrap();
		let mut draft = collection.draft("Set up test");
		draft
			.set_source(
				"alice",
				Some(Source::Broadcast {
					path: "guests/alice/camera.hang".parse().unwrap(),
				}),
			)
			.unwrap();
		draft
			.set_audio(
				"alice",
				Some(moq_scene::Audio::default().with_heard(true).with_muted(true)),
			)
			.unwrap();
		draft
			.set_source(
				"bg",
				Some(Source::Color {
					color: moq_scene::Rgba([0, 0, 0, 255]),
				}),
			)
			.unwrap();
		let mut bg = Item::new("bg", fill);
		bg.filters = vec![gray.clone()];
		for (i, item) in [bg, Item::new("alice", fill), Item::new("alice", fill)]
			.into_iter()
			.enumerate()
		{
			draft.insert_item(&Layer::scene("Scene"), i, item).unwrap();
		}
		draft.insert_item(&Layer::top(), 0, Item::new("alice", fill)).unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		let start = collection.clone();

		let mut draft = collection.draft("Remove from scenes");
		assert!(room.take_off(&mut draft, "alice").unwrap());
		let edit = draft.finish().unwrap();
		collection.apply(&edit).unwrap();
		let bg = &collection.scenes()[0].items;
		assert_eq!(bg.len(), 1);
		assert_eq!(
			(bg[0].source.as_str(), bg[0].filters.as_slice()),
			("bg", [gray].as_slice())
		);
		assert!(collection.top().is_empty());
		assert!(!collection.audio()["alice"].heard());
		assert!(collection.audio()["alice"].muted());
		assert!(collection.sources().contains_key("alice"), "the guest stays a source");

		let mut again = collection.draft("Remove from scenes");
		assert!(
			!room.take_off(&mut again, "alice").unwrap(),
			"nothing is left to take off"
		);
		collection.apply(&edit.inverse()).unwrap();
		assert_eq!(collection, start);
	}

	#[tokio::test(start_paused = true)]
	async fn a_guest_already_in_the_collection_is_tracked_without_being_added() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let mut collection = Collection::new();
		let mut draft = collection.draft("Set up test");
		draft
			.set_source(
				"bob",
				Some(Source::Broadcast {
					path: "guests/bob/camera.hang".parse().unwrap(),
				}),
			)
			.unwrap();
		collection.apply(&draft.finish().unwrap()).unwrap();
		let path = Path::new("bob/camera.hang").unwrap();
		assert_eq!(room.observe(&path, true, &collection, &History::new()), None);
		assert!(room.participants()["bob"].camera);
		assert_eq!(room.sources_of(&collection, "bob"), ["bob"]);
		assert!(room.sources_of(&collection, "alice").is_empty());
	}
}
