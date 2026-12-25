//! Guests: people who join the studio's room from a web page, whose camera and
//! screen become broadcast sources.
//!
//! The room is a path prefix on the studio's relay. Inviting a guest signs a
//! short-lived token that publishes only under its own `<identity>/`, and
//! hands it to the join page in a link's fragment, which no server logs. The
//! guest publishes `<identity>/camera.hang` and `<identity>/screen.hang`, as
//! [`@moq/room`](https://www.npmjs.com/package/@moq/room) does, and the studio adds
//! each as a [`Source::Broadcast`] in no scene or audio scene when it is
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
//!
//! A phone paired as a [remote] drives the show from the same room.

pub mod remote;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context;
use moq_net::Path;
use moq_scene::{Collection, Draft, Filter, History, Item, Layer, Slot, Source, Video};
use url::Url;

use crate::engine::{Engine, State};

/// The domain `.github/workflows/join.yml` deploys `js/join` to.
const JOIN_PAGE: &str = "https://join.studio.moq.dev/";

/// The prefix of each guest's renewed tokens, which the room's announcements
/// hide; [`Room::renewal_path`] names the rest. `js/join` reads the same path.
const RENEW: &str = ".renew";

/// The track holding a guest's renewed tokens, one group each. `js/join` reads
/// the same name.
const TOKEN_TRACK: &str = "token";

/// The prefix of each guest's return feed, which the room's announcements hide;
/// [`Room::feed_path`] names the rest. `js/join` reads the same path.
const RETURN: &str = ".return";

/// Where the studio's session in the room serves the program, which every
/// guest's return feed shows. The room's announcements hide it.
pub const PROGRAM: &str = ".program";

/// The most guests a scene's tiles take on their own; more wait under Add.
pub const MAX_GUESTS: usize = 4;

/// The shortest `--guest-expiry`: half of it must leave room for a renewal to
/// reach the guest and the relay before the token it replaces expires.
const MIN_EXPIRY: Duration = Duration::from_secs(60);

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
	/// own connection must be allowed to subscribe to. Needs `--room-key`.
	#[usage(long)]
	pub room: Option<String>,

	/// The key that signs guest tokens, as `moq auth generate` writes it. Its
	/// scope must stay inside the room, so a stolen key cannot sign for the rest
	/// of the relay; an unscoped key is refused.
	#[usage(long, value_hint = usage_rs::ValueHint::FilePath, extensions("jwk", "json"))]
	pub room_key: Option<PathBuf>,

	/// The join page a guest opens, `js/join` hosted anywhere. Its link carries
	/// the room's relay URL, the guest's name, and its token in the fragment.
	/// A remote's page is beside it, so a directory ends with `/`. Defaults to
	/// `https://join.studio.moq.dev/`.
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
		let page = self
			.join_page
			.clone()
			.unwrap_or_else(|| Url::parse(JOIN_PAGE).expect("the default join page is a URL"));
		let connect = connect.context("guests join through the relay; set one in Settings, Destinations")?;
		let removals = beside(key, "guests");
		let remotes = beside(key, "remotes");
		let key = moq_auth::Key::from_file(key).with_context(|| format!("reading the room key {}", key.display()))?;
		let expiry = self.guest_expiry.map_or(DEFAULT_EXPIRY, Duration::from);
		let room = Room::new(connect, room, key, page, expiry)?;
		let mut room = room.remember(removals)?;
		room.remotes = remote::Remotes::load(remotes)?;
		Ok(Some(room))
	}
}

/// Where what the room key's tokens bound is kept beside it, whichever scene
/// file the studio opens: `room.<what>.toml` for `room.jwk`. The guests removed
/// from scenes, how often each was let back in, and who appeared on their own
/// are in `guests`, and the phones paired as remotes in `remotes`.
fn beside(key: &std::path::Path, what: &str) -> PathBuf {
	let mut name = key.file_stem().unwrap_or_default().to_os_string();
	name.push(format!(".{what}.toml"));
	key.with_file_name(name)
}

/// Replace the file at `path` with `text` whole, so a crash never leaves half
/// a file.
fn replace(path: &std::path::Path, text: &str) -> anyhow::Result<()> {
	let context = || format!("writing {}", path.display());
	let dir = match path.parent() {
		Some(dir) if !dir.as_os_str().is_empty() => dir,
		_ => std::path::Path::new("."),
	};
	let mut file = tempfile::NamedTempFile::new_in(dir).with_context(context)?;
	std::io::Write::write_all(&mut file, text.as_bytes()).with_context(context)?;
	file.persist(path).map_err(|err| err.error).with_context(context)?;
	Ok(())
}

/// The guests' file [`beside`] the key.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Removals {
	/// The guests whose tokens are not renewed until the host makes them a new link.
	#[serde(default)]
	removed: BTreeSet<String>,
	/// Each guest's [`Participant::generation`], when not zero.
	#[serde(default)]
	generation: BTreeMap<String, u64>,
	/// The guests who [appeared](Participant::appeared) on their own since
	/// their newest link.
	#[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
	appeared: BTreeSet<String>,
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
	/// Bumped when who is renewed changes, which wakes the renewals and the
	/// return feeds.
	changed: tokio::sync::watch::Sender<()>,
	/// The session publishing the renewals, once it dials.
	session: OnceLock<moq_tokio::connection::Monitor>,
	/// What that session publishes, once it dials.
	origin: OnceLock<moq_net::origin::Producer>,
	/// What that session reads, once it dials: the remotes' presses.
	heard: OnceLock<moq_net::origin::Producer>,
	/// The phones paired as remotes.
	remotes: remote::Remotes,
}

/// One guest the studio knows of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Participant {
	/// The newest link the host made for this guest this session, if any.
	pub invite: Option<Invite>,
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
	/// Whether they appeared on their own in a tile since their newest link,
	/// across restarts, after which where they are shown is the host's to say:
	/// a reconnect never undoes the host taking them off.
	pub appeared: bool,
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
			page.scheme() == "https" || (page.scheme() == "http" && loopback(&page)),
			"browsers open the camera only on a secure page, so the join page {page} must be https://, \
			 or http:// on localhost"
		);
		anyhow::ensure!(
			expiry >= MIN_EXPIRY,
			"a join link must last at least a minute, so a renewal reaches each guest before their token expires"
		);
		let path = Path::new(room).with_context(|| format!("invalid room `{room}`"))?;
		anyhow::ensure!(!path.is_empty(), "the room needs a path");
		let base = Path::new(connect.path().trim_matches('/')).context("invalid --connect path")?;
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
			changed: Default::default(),
			session: Default::default(),
			origin: Default::default(),
			heard: Default::default(),
			remotes: Default::default(),
		};
		// Sign once now, so a key that cannot sign for guests or for the studio's
		// own session fails at startup.
		room.sign("guest", 0)?;
		room.sign_session()?;
		room.sign_remote("remote", 0)?;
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
			participants.entry(identity).or_default().generation = generation;
		}
		for identity in removals.appeared {
			participants.entry(identity).or_default().appeared = true;
		}
		self.removals = Some(path);
		Ok(self)
	}

	/// Refuse every change to what is kept beside the key from now on, once
	/// any under way is kept, as the studio leaves the room: the room it
	/// joins next reads the files after this, so it misses none, such as a
	/// remote's removal, which it would otherwise undo.
	pub fn leave(&self) {
		self.left.store(true, Ordering::SeqCst);
		drop(self.participants.lock().unwrap());
		self.remotes.leave();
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
		let participant = participants.entry(identity.to_string()).or_default();
		let before = participant.clone();
		change(participant);
		let saved = self.save_removals(participants);
		if saved.is_err() {
			participants.insert(identity.to_string(), before);
		}
		saved
	}

	/// Write the removals to their file, if they are kept in one.
	fn save_removals(&self, participants: &BTreeMap<String, Participant>) -> anyhow::Result<()> {
		let Some(path) = &self.removals else { return Ok(()) };
		let removed = participants.iter().filter(|(_, participant)| participant.removed);
		let generation = participants
			.iter()
			.filter(|(_, participant)| participant.generation > 0);
		let appeared = participants.iter().filter(|(_, participant)| participant.appeared);
		let removals = Removals {
			removed: removed.map(|(identity, _)| identity.clone()).collect(),
			generation: generation
				.map(|(identity, participant)| (identity.clone(), participant.generation))
				.collect(),
			appeared: appeared.map(|(identity, _)| identity.clone()).collect(),
		};
		replace(path, &toml::to_string(&removals)?)
	}

	/// The room, relative to the studio's connection.
	pub fn path(&self) -> &Path {
		&self.path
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
		for source in collection.sources.values() {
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
		// The room's announcements hide a path segment starting with `.`, so the
		// studio would never see this guest join.
		anyhow::ensure!(!name.starts_with('.'), "a guest's name cannot start with `.`");
		let mut participants = self.participants.lock().unwrap();
		// A link the room joined next would never renew.
		anyhow::ensure!(!self.left.load(Ordering::SeqCst), LEFT);
		let removed = participants.get(name).is_some_and(|participant| participant.removed);
		let appeared = participants.get(name).is_some_and(|participant| participant.appeared);
		let generation = participants.get(name).map_or(0, |participant| participant.generation);
		// Refused before anything changes, as a name that cannot be a guest.
		let (token, expires) = self.sign(name, generation + u64::from(removed))?;
		// A new link lets a removed guest back in, under a new generation, so a
		// token from before the removal cannot read the renewals.
		if removed {
			self.change(&mut participants, name, |participant| {
				participant.removed = false;
				participant.generation += 1;
			})?;
		}
		let link = self.link(self.page.clone(), name, &token, generation + u64::from(removed));
		let invite = Invite { link, expires };
		// A new link may appear on its own again.
		if appeared {
			self.change(&mut participants, name, |participant| participant.appeared = false)?;
		}
		participants.entry(name.to_string()).or_default().invite = Some(invite.clone());
		drop(participants);
		self.changed.send_replace(());
		Ok(invite)
	}

	/// `page` with the room's relay, `name`, its `token`, and its `generation`
	/// in the fragment, which the browser never sends to a server.
	fn link(&self, mut page: Url, name: &str, token: &str, generation: u64) -> Url {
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
			self.change(&mut participants, identity, |participant| participant.removed = true)?;
		}
		drop(participants);
		self.changed.send_replace(());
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

	/// A receiver that sees each change to who is renewed.
	pub fn changes(&self) -> tokio::sync::watch::Receiver<()> {
		self.changed.subscribe()
	}

	/// What the studio's session in the room publishes, once it dials.
	pub fn origin(&self) -> Option<&moq_net::origin::Producer> {
		self.origin.get()
	}

	/// Why the session publishing guests' renewed tokens is not connected, if it
	/// is not.
	pub fn renewal_failure(&self) -> Option<String> {
		use moq_tokio::connection::Phase;
		let failure = match self.session.get()?.state().phase {
			Phase::Connecting { failure } | Phase::Disconnected { failure } | Phase::Closed { failure } => failure?,
			Phase::Connected { .. } | Phase::Migrating { .. } => return None,
		};
		Some(format!("{:#}", anyhow::Error::from(failure)))
	}

	/// Whether the session publishing guests' renewed tokens stopped for good,
	/// such as on a first dial that failed, which is never retried.
	pub fn renewal_failed(&self) -> bool {
		use moq_tokio::connection::Phase;
		self.session
			.get()
			.is_some_and(|session| matches!(session.state().phase, Phase::Closed { failure: Some(_) }))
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
	/// renewals, the return feeds, the program they show, and the remotes'
	/// desks, and reads only the remotes' presses.
	fn sign_session(&self) -> anyhow::Result<(String, kio::clock::Wall)> {
		let claims = moq_auth::Claims::default()
			.with_root(self.root.as_str())
			.with_publish([
				RENEW.parse::<moq_auth::Prefix>()?,
				RETURN.parse::<moq_auth::Prefix>()?,
				PROGRAM.parse::<moq_auth::Prefix>()?,
				(remote::DESK).parse::<moq_auth::Prefix>()?,
			])
			.with_subscribe([(remote::PRESS).parse::<moq_auth::Prefix>()?]);
		self.sign_claims(claims)
			.context("the room key cannot sign the studio's own session in the room")
	}

	/// Sign `claims` to expire no sooner than one `--guest-expiry` from now.
	fn sign_claims(&self, claims: moq_auth::Claims) -> anyhow::Result<(String, kio::clock::Wall)> {
		// Whole seconds, as the token carries them: issued rounded down and
		// expiring rounded up, so a renewal every half expiry always comes first.
		let now = kio::clock::wall().saturating_duration_since(kio::clock::Wall::UNIX_EPOCH);
		let issued = kio::clock::Wall::UNIX_EPOCH + Duration::from_secs(now.as_secs());
		let end = now + self.expiry;
		let expires =
			kio::clock::Wall::UNIX_EPOCH + Duration::from_secs(end.as_secs() + u64::from(end.subsec_nanos() > 0));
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
		let source = self.path.join(path).ok()?.to_string();
		let existing = collection
			.sources
			.values()
			.any(|existing| matches!(existing, Source::Broadcast { path } if *path == source));

		let identity = identity.to_string();
		let mut participants = self.participants.lock().unwrap();
		let participant = participants.entry(identity.clone()).or_default();
		match kind {
			Kind::Camera => participant.camera = online,
			Kind::Screen => participant.screen = online,
		}
		drop(participants);
		self.changed.send_replace(());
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

	/// Take the guest called `identity` off the program in `draft`: their
	/// items, the items showing a clone of their sources, and the masks
	/// reading them leave every layer, and their sound leaves every audio
	/// scene. Returns whether that changed anything.
	pub fn take_off(&self, draft: &mut Draft, identity: &str) -> Result<bool, moq_scene::Error> {
		let before = draft.collection().clone();
		let sources = self.sources_of(&before, identity);
		let ours = |name: &str| sources.iter().any(|source| source == name);
		// A clone shows the same capture, and a mask puts their picture on air.
		let shows = |item: &Item| ours(before.capture(&item.source));
		let reads = |filter: &Filter| filter.source().is_some_and(ours);

		let placed: Vec<(Layer, usize)> = before
			.layers()
			.flat_map(|(layer, items)| {
				let at = items.iter().enumerate().filter(|(_, item)| shows(item));
				at.map(move |(index, _)| (layer.clone(), index)).collect::<Vec<_>>()
			})
			.collect();
		// Back to front, so each index still names the item found.
		for (layer, index) in placed.into_iter().rev() {
			draft.remove_item(&layer, index)?;
		}

		let masked: Vec<(Layer, usize, Item)> = draft
			.collection()
			.layers()
			.flat_map(|(layer, items)| {
				let at = items
					.iter()
					.enumerate()
					.filter(|(_, item)| item.filters.iter().any(reads));
				at.map(move |(index, item)| (layer.clone(), index, item.clone()))
					.collect::<Vec<_>>()
			})
			.collect();
		for (layer, index, mut item) in masked {
			item.filters.retain(|filter| !reads(filter));
			draft.set_item(&layer, index, item)?;
		}
		let masked: Vec<(String, Video)> = before
			.video
			.iter()
			.filter(|(_, video)| video.filters.iter().any(reads))
			.map(|(name, video)| (name.clone(), video.clone()))
			.collect();
		for (name, mut video) in masked {
			video.filters.retain(|filter| !reads(filter));
			draft.set_video(&name, Some(video))?;
		}

		let mut scenes = draft.collection().audio_scenes.clone();
		for scene in &mut scenes {
			scene.sounds.retain(|sound| !ours(sound));
		}
		draft.set_audio_scenes(scenes)?;
		Ok(*draft.collection() != before)
	}

	/// The source in `collection` playing the room-relative broadcast `path`.
	fn source_at(&self, collection: &Collection, path: &Path) -> Option<String> {
		let played = self.path.join(path).ok()?.to_string();
		let mut sources = collection.sources.iter();
		let found = sources.find(|(_, source)| matches!(source, Source::Broadcast { path } if *path == played));
		found.map(|(name, _)| name.clone())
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
		collection.sources.iter().filter_map(move |(name, source)| {
			let (guest, kind) = self.guest_of(source)?;
			(guest.as_str() == identity).then_some((name, kind))
		})
	}

	/// The guest `source` plays, and which of their broadcasts.
	fn guest_of(&self, source: &Source) -> Option<(Path, Kind)> {
		guest_in(&self.path, source)
	}

	/// Whether `source` plays a broadcast of a guest in the room, announced
	/// now.
	fn here(&self, source: &Source) -> bool {
		let Some((identity, kind)) = self.guest_of(source) else {
			return false;
		};
		let participants = self.participants.lock().unwrap();
		participants.get(identity.as_str()).is_some_and(|guest| match kind {
			Kind::Camera => guest.camera,
			Kind::Screen => guest.screen,
		})
	}
}

/// Where `source` would take a tile of `scene`: after its last layer in a
/// slot, so a logo stays in front. `None` for a scene with no slots, or one
/// showing it already, under its name or another playing the same broadcast.
pub fn tile(collection: &Collection, scene: &str, source: &str) -> Option<usize> {
	let items = &collection.scene(scene)?.items;
	let last = items.iter().rposition(|item| item.slot.is_some())?;
	let broadcast = |name: &str| match collection.sources.get(collection.capture(name)) {
		Some(Source::Broadcast { path }) => Some(path),
		_ => None,
	};
	let wanted = broadcast(source);
	let showing = |item: &Item| {
		collection.capture(&item.source) == source || wanted.is_some() && broadcast(&item.source) == wanted
	};
	if items.iter().any(showing) {
		return None;
	}
	Some(last + 1)
}

/// How many guests in `room` the tiles of `scene` show: a guest who left
/// keeps their tile, closed until they are back or [`place`] gives it to
/// another, but not their place among the guests.
fn tiled(collection: &Collection, room: &Room, scene: &str) -> usize {
	let items = collection.scene(scene).map_or(&[][..], |scene| &scene.items);
	let guests = items.iter().filter(|item| {
		let shown = collection.sources.get(collection.capture(&item.source));
		item.slot == Some(Slot::Tile) && shown.is_some_and(|shown| room.here(shown))
	});
	guests.count()
}

/// Where in its scene the next guest to appear on their own goes.
enum Place {
	/// A new tile after the others.
	Next,
	/// The tile at this index the studio gave a guest who has since left,
	/// in place of them.
	Taken(usize),
}

/// Where in `scene` the next guest to appear on their own goes: a new tile
/// while the tiles hold fewer than [`MAX_GUESTS`] guests of the room, here
/// or not, and once they hold that many the [auto](Item::auto) tile of one
/// who has left, so one coming back cannot make a fifth. A tile the host
/// gave a guest stays theirs, even one who once appeared on their own; with
/// none to take there is no place.
fn place(collection: &Collection, room: &Room, scene: &str) -> Option<Place> {
	let items = &collection.scene(scene)?.items;
	let guests: Vec<(usize, &Item, &Source)> = (items.iter().enumerate())
		.filter(|(_, item)| item.slot == Some(Slot::Tile))
		.filter_map(|(index, item)| Some((index, item, collection.sources.get(collection.capture(&item.source))?)))
		.filter(|(_, _, shown)| room.guest_of(shown).is_some())
		.collect();
	if guests.len() < MAX_GUESTS {
		return Some(Place::Next);
	}
	let left = guests
		.into_iter()
		.find(|(_, item, shown)| item.auto && !room.here(shown));
	left.map(|(index, ..)| Place::Taken(index))
}

/// The audio scenes with the guest shown by the tile at `index` of `scene`
/// no longer heard on program, as [`appear`] had them, once the studio gives
/// that tile to another, so they are not heard there unseen when back.
/// `None` while a layer elsewhere, in a scene or the top layer, still shows
/// them. The other mixes stay as the host set them.
fn unheard(collection: &Collection, scene: &str, index: usize) -> Option<Vec<moq_scene::AudioScene>> {
	let gone = collection.capture(&collection.scene(scene)?.items.get(index)?.source);
	let others = collection.scenes.iter().flat_map(|other| {
		let elsewhere = move |(at, _): &(usize, &Item)| other.name != scene || *at != index;
		other.items.iter().enumerate().filter(elsewhere).map(|(_, item)| item)
	});
	if others
		.chain(&collection.top)
		.any(|item| collection.capture(&item.source) == gone)
	{
		return None;
	}
	let mut scenes = collection.audio_scenes.clone();
	scenes.iter_mut().find(|audio| audio.program)?.sounds.remove(gone);
	Some(scenes)
}

/// Show the guest playing from `source` in the next tile of `scene`, the
/// one on program, and hear them on program, as one edit the host can undo,
/// if [`tile`] finds one and the tiles show fewer than [`MAX_GUESTS`]
/// guests still in `room`, marking them [appeared](Participant::appeared).
/// Once the tiles hold four guests, here or not, they take the tile one who
/// appeared on their own and left had, in place of them, or wait under Add
/// with no such tile; see [`place`]. Says whether it did.
pub fn appear(state: &mut State, room: &Room, scene: Option<&str>, source: &str) -> anyhow::Result<bool> {
	let Some(scene) = scene else { return Ok(false) };
	if tiled(state.collection(), room, scene) >= MAX_GUESTS {
		return Ok(false);
	}
	let Some(next) = tile(state.collection(), scene, source) else {
		return Ok(false);
	};
	let layer = Layer::scene(scene);
	let Some(place) = place(state.collection(), room, scene) else {
		return Ok(false);
	};
	let mut draft = state.collection().draft(format!("`{source}` joins `{scene}`"));
	// A tile of their own, shown, with nothing of the look the host gave
	// whoever had it before.
	let item = Item {
		slot: Some(Slot::Tile),
		auto: true,
		..Item::new(source, moq_scene::Rect::default())
	};
	match place {
		Place::Taken(index) => {
			if let Some(scenes) = unheard(state.collection(), scene, index) {
				draft.set_audio_scenes(scenes)?;
			}
			draft.set_item(&layer, index, item)?;
		}
		Place::Next => draft.insert_item(&layer, next, item)?,
	}
	if state.collection().sources.get(source).is_some_and(Source::has_audio) {
		draft.hear(source)?;
	}
	let identity = state
		.collection()
		.sources
		.get(source)
		.and_then(|shown| room.guest_of(shown));
	// Kept before they go on, so a latch that cannot be saved never leaves
	// them on air with nothing keeping them off once the host undoes it.
	let latch = |appeared: bool| match &identity {
		Some((identity, _)) => {
			let mut participants = room.participants.lock().unwrap();
			room.change(&mut participants, identity.as_str(), |participant| {
				participant.appeared = appeared
			})
		}
		None => Ok(()),
	};
	latch(true)?;
	if let Err(err) = state.commit(draft, None) {
		if let Err(undone) = latch(false) {
			// Forgotten here even so, so they may appear on their next
			// join, and the next write of the file forgets it there too.
			if let Some((identity, _)) = &identity
				&& let Some(guest) = room.participants.lock().unwrap().get_mut(identity.as_str())
			{
				guest.appeared = false;
			}
			tracing::warn!(error = format!("{undone:#}"), "cannot forget a guest's appearance");
		}
		return Err(err);
	}
	state.shifted(scene);
	Ok(true)
}

/// Whether `source` plays a guest's camera and microphone, or their screen, in
/// the room at `room`, as [`Room::path`] gives it.
pub fn plays_guest(room: &Path, source: &Source) -> bool {
	guest_in(room, source).is_some()
}

/// The guest `source` plays in the room at `room`, and which of their
/// broadcasts.
fn guest_in(room: &Path, source: &Source) -> Option<(Path, Kind)> {
	let Source::Broadcast { path } = source else {
		return None;
	};
	guest(&Path::new(path).ok()?.strip_prefix(room)?)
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
fn local(url: &Url) -> bool {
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
		confined(&scope.publish) && confined(&scope.subscribe),
		"the room key's scope reaches outside the room `{room}`; generate one with \
		 `moq auth generate --root {room} --publish '' --subscribe ''`"
	);
	Ok(())
}

/// Follow `room`'s announcements in `origin`, scoped to it, until the engine
/// leaves it, adding each guest's broadcasts as sources.
pub async fn run(engine: Arc<Engine>, room: Arc<Room>, origin: moq_net::origin::Consumer) {
	let mut announced = origin.announced();
	while let Some(event) = announced.next().await {
		use moq_net::announce::Event;
		let (announce, online) = match event {
			Event::Present(announce) => (announce, true),
			Event::Absent(announce) => (announce, false),
			_ => continue,
		};
		let path = announce.prefix;
		let mut state = engine.state.lock().unwrap();
		if let Some((name, source)) = room.observe(&path, online, state.collection(), state.history()) {
			// Not the host's edit, so it stays out of what they undo and redo.
			// It is in no scene or audio scene, so the guest reaches the
			// program only once the host places them or puts their sound in an
			// audio scene, or they appear on their own below.
			let mut draft = state.collection().draft(format!("Add guest `{name}`"));
			let added = draft
				.set_source(&name, Some(source))
				.map_err(anyhow::Error::from)
				.and_then(|()| state.apply_outside(draft));
			match added {
				Ok(()) => tracing::info!(source = %name, %path, "a guest joined"),
				Err(err) => tracing::error!(source = %name, error = format!("{err:#}"), "cannot add a guest"),
			}
		}
		// A guest the host removed, or one who appeared once already, stays
		// where the host put them until a new link.
		let camera = guest(&path).is_some_and(|(identity, kind)| {
			let participants = room.participants.lock().unwrap();
			let settled = participants
				.get(identity.as_str())
				.is_some_and(|guest| guest.removed || guest.appeared);
			kind == Kind::Camera && !settled
		});
		if online && camera && engine.guests_appear() {
			let Some(name) = room.source_at(state.collection(), &path) else {
				continue;
			};
			let program = state.compositor.program_scene().map(str::to_string);
			match appear(&mut state, &room, program.as_deref(), &name) {
				Ok(true) => tracing::info!(source = %name, "a guest appeared on their own"),
				Ok(false) => {}
				Err(err) => tracing::error!(source = %name, error = format!("{err:#}"), "cannot show a guest"),
			}
		}
	}
	tracing::warn!("the room's announcements ended");
}

/// A room ready for the engine to [join](Engine::join), with the studio's
/// session in it, which renews its guests' tokens, and what its remotes
/// drive, if any.
pub struct Joining {
	pub(crate) room: Arc<Room>,
	pub(crate) renewal: Option<Renewal>,
	pub(crate) remotes: Option<remote::Service>,
}

impl Joining {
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
			renewal: Some(renewal),
			remotes: None,
		}))
	}

	/// Let the room's remotes drive `board` for as long as the engine
	/// follows the room.
	pub fn driving(self, board: std::sync::Weak<dyn remote::Board>) -> Self {
		let remotes = remote::Service::new(self.room.clone(), board);
		Self {
			remotes: Some(remotes),
			..self
		}
	}

	/// `room` with no session in it, so no guest is renewed or fed.
	#[cfg(test)]
	pub fn offline(room: Room) -> Self {
		Self {
			room: Arc::new(room),
			renewal: None,
			remotes: None,
		}
	}
}

/// The studio's own session in the room, which publishes each renewed guest's
/// tokens, and renews its own.
pub struct Renewal {
	renewals: Renewals,
	connection: moq_tokio::Connecting,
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
		client.url = None;
		client.tls.cert = None;
		client.tls.key = None;
		client.tls.identity = None;
		let (token, _) = room.sign_session()?;
		client.tokens = vec![token.try_into()?];
		client.version = vec![LITE_07.parse().map_err(anyhow::Error::msg)?];
		let client = client
			.init(quic)
			.context("cannot set up the studio's session in the room")?;
		let origin = moq_tokio::origin::spawn();
		let heard = moq_tokio::origin::spawn();
		let connection = client
			.with_publisher(&origin)
			.with_subscriber(heard.clone())
			.connect(room.url.clone());
		let endpoint = crate::engine::air::endpoint(&room.url);
		crate::health::report_failed_dial("joining the guests' room", endpoint, connection.monitor());
		let _ = room.session.set(connection.monitor());
		let _ = room.origin.set(origin.clone());
		let _ = room.heard.set(heard);
		let renewals = Renewals::new(room, origin);
		Ok(Self { renewals, connection })
	}

	/// Publish a token to each guest as they join, and renew every token, the
	/// session's own included, every half `--guest-expiry`, until the engine
	/// leaves the room.
	pub async fn run(mut self) {
		let room = self.renewals.room.clone();
		let period = room.expiry / 2;
		let mut renew = kio::clock::interval_at(kio::clock::now().saturating_add(period), period);
		let mut changes = room.changes();
		loop {
			self.renewals.sync();
			tokio::select! {
				_ = renew.tick() => {
					match room.sign_session().and_then(|(token, _)| Ok(token.try_into()?)) {
						Ok(token) => self.connection.tokens().set(vec![token]),
						Err(err) => tracing::error!(error = format!("{err:#}"), "cannot renew the studio's session in the room"),
					}
					self.renewals.renew();
				}
				// The room outlives this loop, so its changes never end.
				_ = changes.changed() => {}
			}
		}
	}
}

/// The moq-lite version that carries a token on a live session.
const LITE_07: &str = "moq-lite-07-wip";

/// Each renewed guest's token track, in the origin the studio's session in the
/// room publishes.
struct Renewals {
	room: Arc<Room>,
	origin: moq_net::origin::Producer,
	tracks: BTreeMap<String, Renewed>,
}

/// One guest's token track, ended when dropped.
struct Renewed {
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
			if let Err(err) = self.write(identity, renewed) {
				tracing::error!(%identity, error = format!("{err:#}"), "cannot renew a guest's token");
			}
		}
		self.tracks = tracks;
	}

	fn write(&self, identity: &str, renewed: &mut Renewed) -> anyhow::Result<()> {
		let (token, _) = self.room.sign(identity, renewed.generation)?;
		renewed.track.write_frame(moq_net::frame::Frame::new(
			moq_net::Timestamp::unscaled(renewed.next),
			token,
		))?;
		renewed.next += 1;
		Ok(())
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;

	pub(crate) const EXPIRY: Duration = Duration::from_secs(3600);

	pub(crate) fn key(root: &str, publish: &[&str], subscribe: &[&str]) -> moq_auth::Key {
		let patterns = |texts: &[&str]| texts.iter().map(|text| text.parse().unwrap()).collect();
		moq_auth::Key::generate(moq_auth::Algorithm::ES256, Some(moq_auth::KeyId::random()))
			.unwrap()
			.with_scope(moq_auth::Scope {
				root: root.into(),
				publish: patterns(publish),
				subscribe: patterns(subscribe),
			})
			.unwrap()
	}

	fn room(connect: &str, key: moq_auth::Key) -> anyhow::Result<Room> {
		let page = Url::parse("https://studio.example/join/").unwrap();
		Room::new(&Url::parse(connect).unwrap(), "guests", key, page, EXPIRY)
	}

	pub(crate) fn fragment(link: &Url) -> BTreeMap<String, String> {
		url::form_urlencoded::parse(link.fragment().unwrap().as_bytes())
			.into_owned()
			.collect()
	}

	#[test]
	fn the_guest_flags_come_together_and_need_a_relay() {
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
	}

	#[test]
	fn accepts_a_key_scoped_to_the_room_however_it_is_spelled() {
		room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		room(
			"https://relay.example/show",
			key("", &["show/guests"], &["show/guests"]),
		)
		.unwrap();
		room("https://relay.example/", key("guests", &[""], &[""])).unwrap();
	}

	#[test]
	fn refuses_a_key_too_narrow_to_sign_for_guests() {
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

	#[test]
	fn refuses_a_relay_a_browser_cannot_dial() {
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

	#[test]
	fn refuses_a_join_page_that_cannot_open_the_camera() {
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

	#[test]
	fn a_link_carries_the_room_and_a_token_for_one_guest_in_its_fragment() {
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
		assert!(room.participants()["alice"].invite.is_some());
	}

	#[test]
	fn refuses_a_name_that_is_not_one_literal_segment() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		for name in ["", "  ", "a/b", r"a\/b", "*", "al*ce", ".alice"] {
			assert!(room.invite(name).is_err(), "`{name}` was accepted");
		}
		assert!(room.participants().is_empty());
	}

	#[test]
	fn a_guest_becomes_a_source_once() {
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
				path: "guests/alice/camera.hang".into()
			}
		);
		let mut draft = collection.draft("Add guest");
		draft.set_source(&name, Some(source)).unwrap();
		history
			.apply_outside(&mut collection, &draft.finish().unwrap())
			.unwrap();
		assert!(
			collection.heard(moq_scene::AudioScene::DEFAULT).is_empty(),
			"not on air"
		);
		assert_eq!(
			room.participants()["alice"],
			Participant {
				invite: None,
				camera: true,
				screen: false,
				removed: false,
				generation: 0,
				appeared: false,
			}
		);

		// The same broadcast again, after a restart or a reconnect, is the same source.
		assert_eq!(
			room.observe(&path("alice/camera.hang"), true, &collection, &history),
			None
		);

		// A source already named after the guest pushes the screen's name along.
		collection.sources.insert(
			"alice screen".into(),
			Source::Color {
				color: moq_scene::Rgba([0, 0, 0, 255]),
			},
		);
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

	/// A relay that verifies tokens signed by the operator's key or a room
	/// key scoped to `show/guests`, as `moq auth serve` does.
	pub(crate) struct Relay {
		/// Dials the relay, trusting the certificate it generated.
		pub settings: moq_tokio::connect::Config,
		/// The studio's `--connect` URL, whose token may subscribe to the show.
		pub connect: Url,
		/// The room key.
		pub key: moq_auth::Key,
		_keys: tempfile::TempDir,
	}

	impl Relay {
		pub(crate) async fn start() -> Self {
			moq_tokio::crypto::install_default();
			let keys = tempfile::tempdir().unwrap();
			let admin = moq_auth::Key::generate(moq_auth::Algorithm::ES256, Some(moq_auth::KeyId::random())).unwrap();
			let scoped = key("show/guests", &[""], &[""]);
			for key in [&admin, &scoped] {
				let kid = key.kid.as_ref().unwrap().encode();
				key.public()
					.unwrap()
					.to_file(keys.path().join(format!("{kid}.jwk")))
					.unwrap();
			}
			let mut policy = moq_auth::serve::Policy::default();
			policy.keys = Some(moq_auth::serve::Keys::Dir(keys.path().into()));
			let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
			let auth = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
			let server = moq_auth::serve::Server::new(policy).unwrap();
			tokio::spawn(async move { server.serve(listener).await });

			let mut config = moq_relay::Config::default();
			config.drain_timeout = Some(Duration::ZERO.into());
			config.listen.bind = Some("127.0.0.1:0".parse().unwrap());
			config.listen.tls.generate = vec!["localhost".into()];
			config.auth.url = Some(auth);
			// Every version, as a relay serving the studio and its join page opts into
			// the one that renews tokens in band.
			config.listen.version = moq_net::Versions::default()
				.iter()
				.copied()
				.chain([LITE_07.parse().unwrap()])
				.collect();
			let relay = moq_relay::Relay::load(config).await.unwrap().with_signals(false);
			let addr = relay.quic_addr().unwrap();
			let ready = relay.ready();
			tokio::spawn(relay.run());
			ready.wait().await.unwrap();

			let mut settings = moq_tokio::connect::Config::default();
			// The relay's certificate is generated for this test alone.
			settings.tls.insecure = Some(true);
			let studio = moq_auth::Claims::default()
				.with_root("show")
				.with_subscribe([moq_auth::Prefix::all()]);
			let mut connect = Url::parse(&format!("https://localhost:{}/show", addr.port())).unwrap();
			connect
				.query_pairs_mut()
				.append_pair("jwt", &admin.sign(&studio).unwrap());
			Self {
				settings,
				connect,
				key: scoped,
				_keys: keys,
			}
		}

		/// The room `guests`, its session in the room dialed and running.
		pub(crate) fn room(&self) -> Arc<Room> {
			let page = Url::parse("https://studio.example/join/").unwrap();
			let room = Arc::new(Room::new(&self.connect, "guests", self.key.clone(), page, EXPIRY).unwrap());
			let renewal = Renewal::connect(room.clone(), &self.settings, Default::default()).unwrap();
			tokio::spawn(renewal.run());
			room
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
			page.tokens = vec![fragment["jwt"].clone().try_into().unwrap()];
			page.version = vec![LITE_07.parse().unwrap()];
			page.init(Default::default())
				.unwrap()
				.with_publisher(publish)
				.with_subscriber(read.clone())
				.connect(Url::parse(&fragment["url"]).unwrap())
		}
	}

	/// A guest who opens the link reaches the relay with its token, and the
	/// studio's own connection sees its camera in the room. The studio's session
	/// in the room then hands the guest a fresh token, which the relay accepts in
	/// band, and which no other guest may read.
	#[tokio::test(flavor = "multi_thread")]
	async fn a_guest_joins_and_renews_through_a_relay_that_verifies_tokens() {
		const TIMEOUT: Duration = Duration::from_secs(10);
		let relay = Relay::start().await;
		let client = relay.settings.clone().init(Default::default()).unwrap();

		let subscribe = moq_tokio::origin::spawn();
		let all = moq_auth::Prefix::all().into();
		let mut announced = subscribe.consume().scope("guests", &all).unwrap().announced();
		let _studio = client.with_subscriber(subscribe).connect(relay.connect.clone());

		let room = relay.room();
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
				path: "guests/alice/camera.hang".into()
			}
		);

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
	/// too, and so does a guest having appeared on their own: the state is
	/// the room key's, kept beside it.
	#[test]
	fn a_removal_outlasts_a_restart() {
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
		room.invite("alice").unwrap();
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

		// Appearing on their own outlasts a restart too, until a new link.
		let room = start();
		let mut participants = room.participants.lock().unwrap();
		room.change(&mut participants, "bob", |participant| participant.appeared = true)
			.unwrap();
		drop(participants);
		let room = start();
		assert!(room.participants()["bob"].appeared, "kept across a restart");
		room.invite("bob").unwrap();
		let cleared = start().participants().get("bob").is_none_or(|bob| !bob.appeared);
		assert!(cleared, "a new link clears it");
	}

	/// A guest takes the tile after the scene's last layer in a slot, so a
	/// logo stays in front; the tiles take four guests on their own, and the
	/// host more. A scene with no slots, or showing them already, takes none.
	#[test]
	fn a_guest_takes_the_next_tile_until_four() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let mut collection = Collection::new();
		collection
			.sources
			.insert("Camera".into(), Source::Role { source: None });
		let observe = |collection: &Collection, guest: &str, online: bool| {
			let path = format!("{guest}/camera.hang");
			room.observe(&Path::new(&path).unwrap(), online, collection, &History::new());
		};
		let logo = Source::Color {
			color: moq_scene::Rgba([255, 255, 255, 255]),
		};
		collection.sources.insert("logo".into(), logo);
		for guest in ["alice", "bob", "carol", "dave", "erin"] {
			let path = format!("guests/{guest}/camera.hang");
			collection.sources.insert(guest.into(), Source::Broadcast { path });
		}
		let slot = |source: &str| Item {
			slot: Some(Slot::Tile),
			..Item::new(source, moq_scene::Rect::default())
		};
		let fill = moq_scene::Rect::fill(&collection.canvas);
		collection.scenes[0].items = vec![slot("Camera"), Item::new("logo", fill)];
		collection.validate().unwrap();

		assert_eq!(tile(&collection, "Scene", "alice"), Some(1));
		let path = "guests/alice/camera.hang".to_string();
		collection.sources.insert("Alice".into(), Source::Broadcast { path });
		collection.scenes[0].items.insert(1, slot("Alice"));
		assert_eq!(tile(&collection, "Scene", "alice"), None, "shown under another name");
		collection.scenes[0].items.remove(1);
		collection.sources.remove("Alice");
		for guest in ["alice", "bob", "carol", "dave"] {
			observe(&collection, guest, true);
			assert!(tiled(&collection, &room, "Scene") < MAX_GUESTS);
			let at = tile(&collection, "Scene", guest).unwrap();
			collection.scenes[0].items.insert(at, slot(guest));
			assert_eq!(tile(&collection, "Scene", guest), None, "{guest} is shown");
		}
		assert_eq!(collection.scenes[0].items.last().unwrap().source, "logo");
		assert_eq!(
			tiled(&collection, &room, "Scene"),
			MAX_GUESTS,
			"four guests fill the tiles"
		);
		observe(&collection, "bob", false);
		assert_eq!(
			tiled(&collection, &room, "Scene"),
			MAX_GUESTS - 1,
			"one who left frees a place"
		);
		assert_eq!(tile(&collection, "Scene", "erin"), Some(5), "the host can add a fifth");
		// The host placed bob, so his tile stays his, even once he has
		// appeared on his own elsewhere.
		room.participants.lock().unwrap().get_mut("bob").unwrap().appeared = true;
		assert!(
			place(&collection, &room, "Scene").is_none(),
			"a tile the host gave bob stays his"
		);
		collection.scenes[0].items[2].auto = true;
		let Some(Place::Taken(index)) = place(&collection, &room, "Scene") else {
			panic!("the next guest takes the tile the studio gave bob");
		};
		assert_eq!(index, 2);
		observe(&collection, "bob", true);
		assert!(place(&collection, &room, "Scene").is_none(), "nor while he is back");
		observe(&collection, "bob", false);

		collection.scenes[0].items.retain(|item| item.slot.is_none());
		assert_eq!(tile(&collection, "Scene", "erin"), None, "a scene with no slots");
	}

	/// A guest whose tile the studio gives away is no longer heard on
	/// program, unless a layer elsewhere still shows them, and stays in the
	/// host's other mixes.
	#[test]
	fn a_guest_whose_tile_is_taken_is_heard_only_where_shown() {
		let mut collection = Collection::new();
		let path = "guests/dave/camera.hang".to_string();
		collection.sources.insert("dave".into(), Source::Broadcast { path });
		let tile = Item {
			slot: Some(Slot::Tile),
			auto: true,
			..Item::new("dave", moq_scene::Rect::default())
		};
		collection.scenes[0].items = vec![tile];
		let mut headphones = moq_scene::AudioScene::new("Headphones");
		headphones.sounds.insert("dave".into());
		collection.audio_scenes[0].sounds.insert("dave".into());
		collection.audio_scenes.push(headphones);
		collection.validate().unwrap();

		let scenes = unheard(&collection, "Scene", 0).expect("shown nowhere else");
		assert!(!scenes[0].sounds.contains("dave"), "not on program");
		assert!(scenes[1].sounds.contains("dave"), "still in the headphones");

		let fill = moq_scene::Rect::fill(&collection.canvas);
		let mut other = moq_scene::Scene::new("Other");
		other.items.push(Item::new("dave", fill));
		collection.scenes.push(other);
		assert!(unheard(&collection, "Scene", 0).is_none(), "shown in another scene");
	}

	/// A guest joining is not the host's edit: what the host undid can still
	/// be redone, and undo never takes the guest out. A guest whose source the
	/// host removed comes back under a name of its own, so undoing the removal
	/// still applies.
	#[test]
	fn a_guest_joining_keeps_what_the_host_can_undo_and_redo() {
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
		assert!(collection.sources.contains_key("black"));

		history.seek(&mut collection, 0).unwrap();
		for name in ["alice", "bob", "bob 2"] {
			assert!(collection.sources.contains_key(name), "{name}");
		}
	}

	/// Remove from scenes takes the guest off the program however they reach
	/// it, leaves everything else, and is one edit that undoes whole.
	#[test]
	fn taking_a_guest_off_leaves_nothing_of_them_on_air() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let mut collection = Collection::new();
		let fill = moq_scene::Rect::fill(&collection.canvas);
		let mask = Filter::Mask {
			source: "alice".into(),
			mode: Default::default(),
		};
		let gray = Filter::Grayscale { amount: 1.0 };
		collection.sources.insert(
			"alice".into(),
			Source::Broadcast {
				path: "guests/alice/camera.hang".into(),
			},
		);
		collection
			.sources
			.insert("alice clone".into(), Source::Clone { source: "alice".into() });
		collection.audio_scenes[0].sounds.insert("alice".into());
		collection.audio_scenes.push(moq_scene::AudioScene {
			sounds: ["alice".to_string()].into(),
			..moq_scene::AudioScene::new("Headphones")
		});
		collection.sources.insert(
			"bg".into(),
			Source::Color {
				color: moq_scene::Rgba([0, 0, 0, 255]),
			},
		);
		let mut bg = Item::new("bg", fill);
		bg.filters = vec![mask.clone(), gray.clone()];
		collection.scenes[0].items = vec![bg, Item::new("alice", fill), Item::new("alice clone", fill)];
		collection.top.push(Item::new("alice", fill));
		let video = Video {
			filters: vec![mask],
			..Default::default()
		};
		collection.video.insert("bg".into(), video);
		collection.validate().unwrap();
		let start = collection.clone();

		let mut draft = collection.draft("Remove from scenes");
		assert!(room.take_off(&mut draft, "alice").unwrap());
		let edit = draft.finish().unwrap();
		collection.apply(&edit).unwrap();
		let bg = &collection.scenes[0].items;
		assert_eq!(bg.len(), 1);
		assert_eq!(
			(bg[0].source.as_str(), bg[0].filters.as_slice()),
			("bg", [gray].as_slice())
		);
		assert!(collection.top.is_empty());
		assert!(!collection.video.contains_key("bg"));
		for scene in &collection.audio_scenes {
			assert!(scene.sounds.is_empty(), "{} still holds alice", scene.name);
		}
		assert!(collection.sources.contains_key("alice clone"), "a clone stays a source");

		let mut again = collection.draft("Remove from scenes");
		assert!(
			!room.take_off(&mut again, "alice").unwrap(),
			"nothing is left to take off"
		);
		collection.apply(&edit.inverse()).unwrap();
		assert_eq!(collection, start);
	}

	#[test]
	fn a_guest_already_in_the_collection_is_tracked_without_being_added() {
		let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
		let mut collection = Collection::new();
		collection.sources.insert(
			"bob".into(),
			Source::Broadcast {
				path: "guests/bob/camera.hang".into(),
			},
		);
		let path = Path::new("bob/camera.hang").unwrap();
		assert_eq!(room.observe(&path, true, &collection, &History::new()), None);
		assert!(room.participants()["bob"].camera);
		assert_eq!(room.sources_of(&collection, "bob"), ["bob"]);
		assert!(room.sources_of(&collection, "alice").is_empty());
	}
}
