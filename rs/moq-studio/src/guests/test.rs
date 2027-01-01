use super::*;

pub(crate) const EXPIRY: Duration = Duration::from_secs(3600);

pub(crate) fn key(root: &str, publish: &[&str], subscribe: &[&str]) -> moq_auth::Key {
	let patterns = |texts: &[&str]| -> moq_auth::Prefixes { texts.iter().map(|text| text.parse().unwrap()).collect() };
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

#[tokio::test(start_paused = true)]
async fn a_revoked_guest_cannot_inject_and_reinvite_reconciles_online_sources() {
	let room = room("https://relay.example/show", key("show/guests", &[""], &[""])).unwrap();
	room.invite("alice").unwrap();
	room.stop_renewing("alice").unwrap();

	let collection = Collection::new();
	let history = History::new();
	for share in ["camera", "screen"] {
		let path = Path::new(&format!("alice/{share}.hang")).unwrap();
		assert_eq!(room.observe(&path, true, &collection, &history), None);
	}
	assert!(room.participants()["alice"].camera);
	assert!(room.participants()["alice"].screen);

	room.invite("alice").unwrap();
	let reconciled = room.reconcile(&collection, &history, "alice");
	assert_eq!(reconciled.len(), 2);
	for (name, share) in [("alice", "camera"), ("alice screen", "screen")] {
		let source = Source::Broadcast {
			path: format!("guests/alice/{share}.hang").parse().unwrap(),
		};
		assert!(reconciled.contains(&(name.to_owned(), source)));
	}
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

#[tokio::test]
async fn failed_renewal_publish_wakes_and_reopens_the_track() {
	let clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let key = key("show/guests", &[""], &[""]);
	let room = Arc::new(room("https://relay.example/show", key.clone()).unwrap());
	room.observe(
		&Path::new("alice/camera.hang").unwrap(),
		true,
		&Collection::new(),
		&History::new(),
	);
	let origin = moq_tokio::origin::spawn();
	let mut renewals = Renewals::new(room, origin.exclude(RENEW).unwrap());
	let mut wake = renewals.wake.subscribe();

	let mut recover = async |renewals: &mut Renewals| {
		// Let the retry task arm its timer on this current-thread runtime.
		tokio::task::yield_now().await;
		assert!(!wake.has_changed().unwrap());
		clock.advance(Duration::from_secs(1));
		tokio::task::yield_now().await;
		assert!(wake.has_changed().unwrap(), "no wake after renewal failure");
		wake.borrow_and_update();
		renewals.sync();
		assert!(renewals.tracks["alice"].healthy);
		let token = next_token(&origin.consume(), "alice", 0).await.unwrap();
		key.verify(&token).unwrap();
	};

	// First publication fails. Restore permission without announcing a guest.
	renewals.sync();
	assert!(renewals.tracks.is_empty());
	renewals.origin = origin.clone();
	recover(&mut renewals).await;

	// Fail a periodic write on an already published track.
	let _ = renewals.tracks["alice"].track.clone().finish().unwrap();
	renewals.renew();
	assert!(!renewals.tracks["alice"].healthy);
	recover(&mut renewals).await;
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

impl Renewal {
	pub(crate) fn finish_track(&self, name: &str) {
		let _ = self.renewals.tracks[name].track.clone().finish().unwrap();
	}

	pub(crate) fn token_cursor(&self, name: &str) -> Option<(u64, u64)> {
		self.renewals
			.tracks
			.get(name)
			.filter(|track| track.healthy)
			.map(|track| (track.generation, track.next))
	}
}
