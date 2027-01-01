//! Run the production TypeScript client against the real router without a display.
#[path = "../../../tests/support/commands.rs"]
mod commands;

use super::*;
use crate::guests::{Joining, tests::Relay};

#[tokio::test]
#[ignore = "requires the Bun workspace; run by just test-wire"]
async fn producer_wire_contract() {
	let relay = Relay::start().await;
	let (room, renewal) = relay.room();
	let dir = tempfile::tempdir().unwrap();
	let mut launch = Launch::new(Gpu::noop(), Collection::new());
	launch.destinations = Some(dir.path().join("destinations.toml"));
	launch.recordings = dir.path().join("recordings");
	let sources = moq_tokio::origin::spawn();
	launch.origin = Some(sources.consume());
	launch.guests = Some(Joining {
		room,
		renewal,
		runtime: tokio::runtime::Handle::current(),
	});
	let engine = Engine::start(launch).await.unwrap();
	let app = Client::new(&engine).0;
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
	let output = tokio::task::spawn_blocking(move || {
		std::process::Command::new("bun")
			.current_dir("../../js/studio")
			.args(["--no-install", "src/contract.ts", &format!("http://{address}/")])
			.output()
			.unwrap()
	})
	.await
	.unwrap();
	server.abort();
	engine.shutdown().await.unwrap();
	assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

	let mut fixture: Value = serde_json::from_slice(&output.stdout).unwrap();
	let sent: std::collections::BTreeSet<_> = fixture["commands"]
		.as_array()
		.unwrap()
		.iter()
		.map(|op| op.as_str().unwrap())
		.collect();
	let client = std::fs::read_to_string("../../js/studio/src/api.ts").unwrap();
	assert_eq!(
		commands::client(&client),
		sent,
		"WebSocket coverage against the real mixer"
	);
	assert_eq!(fixture["preview"]["url"], "/api/v1/moq");
	assert_eq!(fixture["invite"]["name"], "Contract");

	// Scene files regenerate runtime IDs. Strip only those IDs before asking
	// the scene graph to check references, paths and nested values.
	let collection = &mut fixture["fake"];
	for scene in collection["scenes"].as_array_mut().unwrap() {
		remove_id(scene);
		for item in scene["items"].as_array_mut().unwrap() {
			remove_id(item);
		}
	}
	for item in collection["top"].as_array_mut().unwrap() {
		remove_id(item);
	}
	serde_json::from_value::<Collection>(collection.take()).unwrap();
}

fn remove_id(value: &mut Value) {
	assert!(value.as_object_mut().unwrap().remove("id").unwrap().is_u64());
}
