use std::time::Duration;

use crate::guests::tests::{Relay, key};

/// A first dial the relay refuses is dialed again, so remote sources arrive once it is accepted.
#[tokio::test(flavor = "multi_thread")]
async fn sources_arrive_after_the_first_dial_fails() {
	const TIMEOUT: Duration = Duration::from_secs(20);
	let relay = Relay::start().await;
	let client = relay.settings.clone().init(Default::default()).unwrap();
	let late = key("show/guests", &[""], &[""]);
	let claims = moq_auth::Claims::default()
		.with_subscribe([moq_auth::Prefix::all()])
		.with_publish([moq_auth::Prefix::all()]);
	let url = relay.dial(&late, claims);

	let origin = moq_tokio::origin::spawn();
	let sources = origin.consume();
	let following = tokio::spawn(super::follow_sources(
		client.clone().with_subscriber(origin),
		url.clone(),
	));
	let refused = client.clone().with_reconnect(false).connect(url.clone()).await;
	assert!(refused.is_err(), "the relay does not trust the key yet");

	relay.trust(&late);
	let guest = moq_tokio::origin::spawn();
	let _camera = guest.route("camera.hang", Default::default()).unwrap();
	let _camera_relay = client.with_publisher(&guest).connect(url).await.unwrap();
	kio::clock::timeout(TIMEOUT, sources.follow("camera.hang", None).unwrap().available())
		.await
		.expect("the source reaches the studio")
		.unwrap()
		.expect("an instance");
	following.abort();
}
