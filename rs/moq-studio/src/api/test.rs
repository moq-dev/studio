#[cfg(feature = "openh264")]
mod e2e;
mod property;
mod stream;

use futures_util::{SinkExt as _, StreamExt as _};
#[cfg(feature = "openh264")]
use moq_auth::{Claims, Prefix};
#[cfg(feature = "openh264")]
use moq_mux::catalog::{CatalogFormat, Stream as _};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio_tungstenite::tungstenite;
use tower::ServiceExt;
#[cfg(feature = "openh264")]
use url::Url;

use super::*;
#[cfg(feature = "openh264")]
use crate::engine::Relay;
use crate::engine::{Gpu, Launch, tests::start_manual};
#[cfg(feature = "openh264")]
use crate::guests::test::{Relay as GuestRelay, token};

const TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn source_json_rejects_unconfined_asset_paths() {
	for path in ["", ".", "../secret", "/etc/passwd", "C:\\secret", "logo\n.png"] {
		let source = serde_json::json!({"kind": "image", "path": path});
		assert!(serde_json::from_value::<Source>(source).is_err(), "{path:?}");
	}
	let source = serde_json::json!({"kind": "image", "path": "./assets/logo.png"});
	let parsed: Source = serde_json::from_value(source).unwrap();
	assert_eq!(serde_json::to_value(parsed).unwrap()["path"], "assets/logo.png");
}

#[tokio::test]
async fn router_enforces_authentication_and_builds_axum_routes() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let mut config = ApiConfig {
		api_token: Some("api-token".into()),
		..ApiConfig::default()
	};
	config.resolve_token().unwrap();
	let app = router(engine.clone(), config).unwrap();
	let response = app
		.clone()
		.oneshot(axum::http::Request::get("/api/v1/state").body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
	let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
		.await
		.unwrap();
	let error: Value = serde_json::from_slice(&bytes).unwrap();
	assert_eq!(error["error"]["code"], "unauthorized");
	let response = app
		.clone()
		.oneshot(
			axum::http::Request::get("/api/v1/state")
				.header(header::AUTHORIZATION, "Bearer api-token")
				.body(Body::empty())
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	let response = app
		.clone()
		.oneshot(
			axum::http::Request::get("/api/v1/preview")
				.header(header::AUTHORIZATION, "Bearer api-token")
				.body(Body::empty())
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
	let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
		.await
		.unwrap();
	let preview: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
	assert_eq!(preview["mode"], "moq");
	assert_eq!(preview["url"], "/api/v1/moq");
	assert_eq!(preview["program"], "program");
	assert_eq!(preview["off_air"], "off-air");
	assert!(!preview.to_string().contains("publish-secret"));
	let response = app
		.clone()
		.oneshot(Request::get("/api/v1/moq").body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::BAD_REQUEST);
	let error: Value = serde_json::from_slice(
		&axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
			.await
			.unwrap(),
	)
	.unwrap();
	assert_eq!(error["error"]["code"], "invalid_input");
	let ticket = preview["token"].as_str().unwrap();
	for request in [
		Request::get("/api/v1/state"),
		Request::get("/api/v1/preview"),
		Request::get("/api/v1/preview/frame"),
		Request::patch("/api/v1/show"),
	] {
		let response = app
			.clone()
			.oneshot(
				request
					.header(header::AUTHORIZATION, format!("Bearer {ticket}"))
					.header(header::CONTENT_TYPE, "application/json")
					.body(Body::from(r#"{"width":640}"#))
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
	}

	let response = app
		.clone()
		.oneshot(
			axum::http::Request::post("/api/v1/scenes")
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header(header::CONTENT_TYPE, "application/json")
				.body(Body::from(r#"{"name":"main"}"#))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
		.await
		.unwrap();
	let state: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
	let scene_id = state["collection"]["scenes"][0]["id"].as_u64().unwrap();
	for _ in 0..2 {
		let response = app
			.clone()
			.oneshot(
				axum::http::Request::post(format!("/api/v1/scenes/{scene_id}/duplicate"))
					.header(header::AUTHORIZATION, "Bearer api-token")
					.body(Body::empty())
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(response.status(), StatusCode::OK);
	}
	let response = app
		.clone()
		.oneshot(
			axum::http::Request::post(format!("/api/v1/scenes/{scene_id}/duplicate"))
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header(header::CONTENT_TYPE, "application/json")
				.body(Body::from(vec![b'x'; MAX_BODY_BYTES + 1]))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
	let error = json_body(response).await;
	assert_eq!(error["error"]["code"], "invalid_input");
	let response = app
		.clone()
		.oneshot(
			axum::http::Request::post(format!("/api/v1/scenes/{scene_id}/duplicate"))
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header(header::CONTENT_TYPE, "text/plain")
				.body(Body::from("{}"))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
	let error = json_body(response).await;
	assert_eq!(error["error"]["code"], "invalid_input");

	let response = app
		.clone()
		.oneshot(
			axum::http::Request::put("/api/v1/sources/title?stream_key=bare-secret")
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header(header::CONTENT_TYPE, "application/json")
				.body(Body::from(r#"{"kind":"text","text":"Hello"}"#))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::BAD_REQUEST);
	let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
		.await
		.unwrap();
	let error: Value = serde_json::from_slice(&bytes).unwrap();
	assert_eq!(error["error"]["code"], "invalid_input");
	assert!(!error.to_string().contains("bare-secret"));

	let source = serde_json::to_vec(&Source::Text(moq_scene::Text::new("Hello").unwrap())).unwrap();
	let response = app
		.clone()
		.oneshot(
			axum::http::Request::put("/api/v1/sources/title")
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header(header::CONTENT_TYPE, "application/json")
				.body(Body::from(source))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	let item = serde_json::json!({
		"source": "title",
		"rect": {"x": 0.0, "y": 0.0, "width": 100.0, "height": 100.0}
	});
	let response = app
		.clone()
		.oneshot(
			axum::http::Request::post(format!("/api/v1/scenes/{scene_id}/items"))
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header(header::CONTENT_TYPE, "application/json")
				.body(Body::from(serde_json::to_vec(&item).unwrap()))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
		.await
		.unwrap();
	let item_id = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["item_id"]
		.as_u64()
		.unwrap();

	let response = app
		.clone()
		.oneshot(
			axum::http::Request::patch(format!("/api/v1/items/{item_id}"))
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header(header::CONTENT_TYPE, "application/json")
				.body(Body::from(r#"{"visible":false}"#))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	for path in ["/api/v1/undo", "/api/v1/redo", "/api/v1/panic"] {
		let response = app
			.clone()
			.oneshot(
				axum::http::Request::post(path)
					.header(header::AUTHORIZATION, "Bearer api-token")
					.body(Body::empty())
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(response.status(), StatusCode::OK, "{path}");
	}

	let response = app
		.clone()
		.oneshot(
			axum::http::Request::get("/api/v1/ws")
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header("connection", "upgrade")
				.header("upgrade", "websocket")
				.header("sec-websocket-version", "13")
				.header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
				.body(Body::empty())
				.unwrap(),
		)
		.await
		.unwrap();
	// `oneshot` cannot complete the socket upgrade, but reaching Axum's
	// upgrade extractor proves the authenticated route was built.
	assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
	let response = app
		.clone()
		.oneshot(
			axum::http::Request::post("/api/v1/scenes")
				.header(header::AUTHORIZATION, "Bearer api-token")
				.header(header::CONTENT_TYPE, "application/json")
				.body(Body::from(vec![b'x'; MAX_BODY_BYTES + 1]))
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn api_serve_survives_past_its_shutdown_grace_period() {
	let (engine, clock) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
	let address = listener.local_addr().unwrap();
	drop(listener);
	let config = ApiConfig {
		listen: address,
		api_token: Some("api-token".into()),
		..ApiConfig::default()
	};
	let server = tokio::spawn(serve(engine.clone(), config));
	let mut stream = None;
	for _ in 0..20 {
		match tokio::net::TcpStream::connect(address).await {
			Ok(connected) => {
				stream = Some(connected);
				break;
			}
			Err(_) => tokio::task::yield_now().await,
		}
	}
	let mut stream = stream.expect("API server started");
	clock.advance(Duration::from_secs(6));
	stream
		.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
		.await
		.unwrap();
	let mut response = Vec::new();
	stream.read_to_end(&mut response).await.unwrap();
	assert!(response.starts_with(b"HTTP/1.1 200"), "{response:?}");
	engine.shutdown().await.unwrap();
	server.await.unwrap().unwrap();
}

#[tokio::test]
async fn stalled_http_body_cannot_block_engine_shutdown() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	shutdown_with_stalled_request(&engine).await;
}

async fn shutdown_with_stalled_request(engine: &Engine) {
	let clock = kio::clock::Installed::current().unwrap();
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let mut stream = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
		.await
		.unwrap();
	let (stop, stopped) = tokio::sync::oneshot::channel();
	let mut server = std::pin::pin!(serve_http(listener, Client::new(engine).0, async {
		stopped.await.unwrap();
	}));

	// Hyper sends Continue only once the handler polls the body. Keep it
	// waiting for the promised bytes through the entire shutdown sequence.
	stream
		.write_all(
			b"PATCH /api/v1/show HTTP/1.1\r\nHost: localhost\r\n\
		Authorization: Bearer api-token\r\nContent-Type: application/json\r\n\
		Content-Length: 2\r\nExpect: 100-continue\r\n\r\n",
		)
		.await
		.unwrap();
	const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
	let mut response = [0; CONTINUE.len()];
	tokio::select! {
		result = &mut server => panic!("server exited before shutdown: {result:?}"),
		result = stream.read_exact(&mut response) => result.unwrap(),
	};
	assert_eq!(&response, CONTINUE);

	stop.send(()).unwrap();
	assert!(futures_util::poll!(&mut server).is_pending());
	clock.advance(Duration::from_secs(5));
	assert!(matches!(
		futures_util::poll!(&mut server),
		std::task::Poll::Ready(Ok(()))
	));
	assert!(!engine.stopped());
	engine.shutdown().await.unwrap();
	assert!(engine.stopped());
}

#[tokio::test]
async fn stopped_renderer_returns_500_for_preview_and_thumbnail() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let api = Client::new(&engine);
	let scene = engine.snapshot().show.collection.scenes()[0].id().as_u64();
	engine.shutdown().await.unwrap();
	for path in ["/preview/frame".to_string(), format!("/scenes/{scene}/frame")] {
		let response = api.send("GET", &path, Value::Null).await;
		assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR, "{path}");
		assert_eq!(json_body(response).await["error"]["code"], "internal");
	}
}

#[tokio::test]
async fn moq_handshake_admission_returns_structured_503() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let state = ServerState::new(
		engine.clone(),
		ApiConfig {
			api_token: Some("api-token".into()),
			..ApiConfig::default()
		},
	);
	let semaphore = state.moq_handshakes.clone();
	let mut held = Vec::new();
	for _ in 0..MAX_MOQ_HANDSHAKES {
		held.push(semaphore.clone().try_acquire_owned().unwrap());
	}
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let app = build_router(state).unwrap();
	let server = tokio::spawn(async move { axum::serve(listener, app).await });
	tokio::task::yield_now().await;
	let protocol = supported_subprotocols(&moq_net::Versions::default())[0].clone();
	use tungstenite::client::IntoClientRequest as _;
	let mut request = format!("ws://{address}/api/v1/moq").into_client_request().unwrap();
	request.headers_mut().insert(
		header::SEC_WEBSOCKET_PROTOCOL,
		HeaderValue::from_str(&protocol).unwrap(),
	);
	let error = tokio_tungstenite::connect_async(request).await.unwrap_err();
	let tungstenite::Error::Http(response) = error else {
		panic!("expected HTTP rejection")
	};
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	let error: Value = serde_json::from_slice(response.body().as_ref().unwrap()).unwrap();
	assert_eq!(error["error"]["code"], "unavailable");
	assert!(error["error"]["message"].is_string());

	drop(held.pop());
	let mut request = format!("ws://{address}/api/v1/moq").into_client_request().unwrap();
	request.headers_mut().insert(
		header::SEC_WEBSOCKET_PROTOCOL,
		HeaderValue::from_str(&protocol).unwrap(),
	);
	let (_, response) = tokio_tungstenite::connect_async(request).await.unwrap();
	assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
	server.abort();
	engine.shutdown().await.unwrap();
}

#[cfg(feature = "openh264")]
#[tokio::test]
#[ignore = "requires software Vulkan and OpenH264; run by just render-sw"]
async fn moq_preview_requires_a_ticket_and_serves_only_preview_routes() {
	kio::clock::host_time();
	moq_tokio::crypto::install_default();
	let mut collection = Collection::new();
	let mut draft = collection.draft("Small preview canvas");
	draft.set_canvas(Canvas::new(320, 180, 30).unwrap()).unwrap();
	collection.apply(&draft.finish().unwrap()).unwrap();
	let engine = Engine::start(Launch::new(Gpu::new().await.unwrap(), collection))
		.await
		.unwrap();
	let state = ServerState::new(
		engine.clone(),
		ApiConfig {
			api_token: Some("api-token".into()),
			..ApiConfig::default()
		},
	);
	let api = Client(build_router(state.clone()).unwrap());
	let descriptor = api.ok("GET", "/preview", Value::Null).await;
	let ticket = descriptor["token"].as_str().unwrap();
	let expired = api.ok("GET", "/preview", Value::Null).await;
	let expired = expired["token"].as_str().unwrap();
	*state.preview_tickets.lock().unwrap().get_mut(expired).unwrap() = kio::clock::now();

	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = listener.local_addr().unwrap();
	let serving = api.0.clone();
	let server = tokio::spawn(async move { axum::serve(listener, serving).await.unwrap() });
	let url: Url = format!("ws://{addr}{}", descriptor["url"].as_str().unwrap())
		.parse()
		.unwrap();
	let mut config = moq_tokio::connect::Config::default();
	config.version = vec!["moq-lite-07".parse().unwrap()];
	let client = config.init(Default::default()).unwrap().with_reconnect(false);
	kio::clock::timeout(TIMEOUT, async {
		for credential in [None, Some("invalid-ticket"), Some("api-token"), Some(expired)] {
			let mut dial = client.clone();
			if let Some(credential) = credential {
				dial = dial.with_credentials(vec![credential.parse().unwrap()]);
			}
			let result = dial.connect(url.clone()).await;
			assert!(result.is_err(), "accepted a missing, invalid or expired ticket");
		}
		let client = client.with_credentials(vec![ticket.parse().unwrap()]);
		let outgoing = moq_tokio::origin::spawn();
		let upload = outgoing.route("program", Default::default()).unwrap();
		upload.announce().unwrap();
		let publish = client.clone().with_publisher(&outgoing).connect(url.clone()).await;
		assert!(publish.is_err(), "a read ticket opened a publisher session");

		let incoming = moq_tokio::origin::spawn();
		let subscriber = client.with_subscriber(incoming.clone());
		let connection = subscriber.clone().connect(url.clone()).await.unwrap();
		assert!(
			subscriber.connect(url).await.is_err(),
			"a second session reused the ticket"
		);
		connection.tokens().answered().await.unwrap();
		let grant = connection.auth().grant().peek().expect("the preview grant");
		assert!(grant.publish.is_empty());
		assert!(grant.subscribe.matches("program") && grant.subscribe.matches("off-air"));
		assert!(!grant.subscribe.matches("guests"));
		let origin = incoming.consume();
		let program = origin.request("program", None).await.unwrap();
		let off_air = origin.request("off-air", None).await.unwrap();
		assert!(origin.request("guests", None).await.is_err());
		assert!(engine.program().request("off-air", None).await.is_err());
		let mut on = moq_mux::catalog::Consumer::<()>::new(&program, CatalogFormat::Hang)
			.await
			.unwrap();
		let mut off = moq_mux::catalog::Consumer::<()>::new(&off_air, CatalogFormat::Hang)
			.await
			.unwrap();
		assert!(off.next().await.unwrap().unwrap().value.video.renditions.is_empty());
		preview_frame(&program, &mut on, 320).await;
		let show = api.ok("POST", "/scenes", json!({"name":"editing"})).await;
		let id = scene_ids(&show).last().unwrap().0;
		api.ok("POST", &format!("/scenes/{id}/off-air"), Value::Null).await;
		preview_frame(&off_air, &mut off, 320).await;

		// Retain both subscriptions across every change. A stale track cannot
		// satisfy the next read because each edit changes the decoded width.
		for (method, path, body, width) in [
			("PATCH", "/show", json!({"width":480}), 480),
			("POST", "/undo", Value::Null, 320),
			("POST", "/redo", Value::Null, 480),
		] {
			api.ok(method, path, body).await;
			tokio::join!(
				preview_frame(&program, &mut on, width),
				preview_frame(&off_air, &mut off, width)
			);
		}
		let mut telemetry = engine.subscribe();
		telemetry
			.wait_for(|s| s.preview_encoders == (true, true))
			.await
			.unwrap();
		connection.close().await.unwrap();
		telemetry
			.wait_for(|s| s.preview_encoders == (false, false))
			.await
			.unwrap();
	})
	.await
	.expect("preview subscriptions, canvas edits and shutdown complete");
	server.abort();
	engine.shutdown().await.unwrap();
}

#[cfg(feature = "openh264")]
async fn preview_frame(
	broadcast: &moq_net::broadcast::Consumer,
	catalog: &mut moq_mux::catalog::Consumer<()>,
	width: u32,
) {
	loop {
		let media = catalog.next().await.unwrap().expect("preview catalog ended").value;
		let Some((track, config)) = media
			.video
			.renditions
			.iter()
			.find(|(_, config)| config.coded_width == Some(width))
		else {
			continue;
		};
		let mut video = moq_video::decode::Consumer::new(broadcast, config, track, Default::default())
			.await
			.unwrap();
		loop {
			if let moq_video::decode::Read::Frame(frame) = video.read().await.unwrap().expect("preview ended") {
				assert_eq!(frame.size(), moq_video::Size::new(width, 180));
				return;
			}
		}
	}
}

#[test]
fn bearer_and_browser_tokens_are_parsed_without_decoding_secrets_into_logs() {
	let mut headers = HeaderMap::new();
	headers.insert(header::AUTHORIZATION, HeaderValue::from_static("bEaReR api-token"));
	assert_eq!(bearer_token(&headers), Some("api-token"));
	headers.insert(
		header::SEC_WEBSOCKET_PROTOCOL,
		HeaderValue::from_static("bearer, api-token"),
	);
	assert_eq!(websocket_protocol(&headers), Some(("bearer", "api-token")));
	for value in ["api-token", "other, api-token", "bearer, ", "bearer, api-token, extra"] {
		headers.insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(value));
		assert_eq!(websocket_protocol(&headers), None);
	}
}

#[test]
fn api_tokens_fit_one_websocket_protocol() {
	let mut config = ApiConfig::default();
	for invalid in [
		"",
		"secret\n",
		"foo bar",
		"trailing ",
		"a,b",
		"b/c",
		"é",
		"a=",
		&"a".repeat(257),
	] {
		config.api_token = Some(invalid.to_owned());
		assert!(config.resolve_token().is_err(), "{invalid:?}");
	}
	for valid in ["!#$%&'*+-.^_`|~09AZaz", &"a".repeat(256)] {
		config.api_token = Some(valid.to_owned());
		assert_eq!(config.resolve_token().unwrap(), valid);
	}
}

#[test]
fn websocket_ticks_include_source_lifecycle_fields() {
	let tick = WsTick {
		kind: "tick",
		revision: 7,
		sources: BTreeMap::from([(
			"camera".into(),
			ApiSourceState {
				kind: "broadcast",
				status: "live",
				error: None,
				heard: true,
				muted: false,
				peak: 0.5,
				playback: None,
				width: Some(1280),
				height: Some(720),
			},
		)]),
		peak_audio_levels: BTreeMap::new(),
		health: ApiHealth {
			frame_time_us: Some(1000),
			gpu_copies: 1,
			encoder_load: 2,
			render_error: None,
		},
		live: "off",
	};
	let value = serde_json::to_value(tick).unwrap();
	assert_eq!(value["type"], "tick");
	assert_eq!(value["sources"]["camera"]["status"], "live");
}

#[test]
fn non_loopback_requires_explicit_credentials_and_transport() {
	let mut config = ApiConfig {
		listen: "0.0.0.0:8080".parse().unwrap(),
		..ApiConfig::default()
	};
	assert!(config.resolve_token().is_err());
	config.api_token = Some("secret".into());
	assert!(config.resolve_token().is_err());
	config.allow_insecure_http = true;
	assert_eq!(config.resolve_token().unwrap(), "secret");
}
#[test]
fn loopback_generates_a_token() {
	let mut config = ApiConfig::default();
	let token = config.resolve_token().unwrap();
	assert!(!token.is_empty());
	assert_eq!(config.api_token.as_deref(), Some(token.as_str()));
}
#[test]
fn errors_redact_credentials() {
	let value = redact_text("relay?token=publish-secret&key=room-secret Bearer api-secret");
	assert!(!value.contains("publish-secret"));
	assert!(!value.contains("room-secret"));
	assert!(!value.contains("api-secret"));
}

#[test]
fn errors_mask_nested_urls_and_preserve_other_text() {
	let value = redact_text("failed\tRTMPS%253A%252F%252Fhost/live/key?x=y\n token%3Dfirst%26second");
	assert_eq!(value, "failed\t[redacted]\n [redacted]");
	let plain = "média\tmissing at path%20with%20spaces (%0A)\n";
	assert_eq!(redact_text(plain), plain);
}

#[test]
fn errors_redact_credentials_case_insensitively() {
	let value = redact_text("TOKEN=one KEY=two bEaReR three");
	assert!(!value.contains("one"));
	assert!(!value.contains("two"));
	assert!(!value.contains("three"));
}

#[test]
fn errors_redact_userinfo_basic_and_punctuated_bearer_credentials() {
	for (message, secret) in [
		("failed https://user:pass@relay.example:4443/show", "user:pass"),
		("failed https://user:pa%2Fss@relay.example/show", "user:pa%2Fss"),
		("failed wss://user:pass@relay.example/show", "user:pass"),
		("failed Basic dXNlcjpwYXNz", "dXNlcjpwYXNz"),
		("failed Authorization:Bearer example-credential", "example-credential"),
		("failed Authorization:Bearer%0Aencoded-secret", "encoded-secret"),
		("failed Authorization:Basic%0Dencoded-secret", "encoded-secret"),
		("failed {\"authorization\":\"Bearer compact-secret\"}", "compact-secret"),
		("failed \"Bearer\": secret", "secret"),
		("failed Bearer:%0Asecret", "secret"),
		("failed Bearer%0Dsecret", "secret"),
	] {
		let redacted = redact_text(message);
		assert!(!redacted.contains(secret), "{message} -> {redacted}");
	}
}

#[test]
fn repeated_scheme_words_preserve_paths_and_mask_an_inline_credential() {
	let segment = "basic-bearer-";
	let path = segment.repeat(MAX_BODY_BYTES / segment.len() - 1);
	let filename = format!("{path}logo.png");
	assert_eq!(redact_text(&filename), filename);
	assert_eq!(redact_text(&format!("{path}Basic:%0Dsecret")), "[redacted]");
}

#[test]
fn preview_tickets_are_consumed_once_and_expire() {
	let tickets = Mutex::new(BTreeMap::from([
		(
			"once".to_owned(),
			kio::clock::now().saturating_add(Duration::from_secs(60)),
		),
		("expired".to_owned(), kio::clock::now()),
	]));
	assert!(consume_preview_ticket(&tickets, "once"));
	assert!(!consume_preview_ticket(&tickets, "once"));
	assert!(!consume_preview_ticket(&tickets, "expired"));
}

#[test]
fn guest_server_failures_map_to_internal_errors() {
	let stopped = ApiError::guest(anyhow::Error::new(crate::engine::ProgramStopped));
	assert_eq!(stopped.status, StatusCode::INTERNAL_SERVER_ERROR);
	let io = ApiError::guest(std::io::Error::other("disk failure").into());
	assert_eq!(io.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[test]
fn websocket_credentials_accept_split_protocol_headers() {
	let mut headers = HeaderMap::new();
	headers.append(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("Bearer"));
	headers.append(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("split-token"));
	assert_eq!(websocket_protocol(&headers), Some(("Bearer", "split-token")));

	let mut headers = HeaderMap::new();
	headers.append(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("bearer"));
	headers.append(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("split-token"));
	assert_eq!(websocket_protocol(&headers), Some(("bearer", "split-token")));
}

#[test]
fn web_paths_reject_traversal_and_mime_types_cover_wasm() {
	for path in ["../secret", "%2e%2e/secret", "nested\\secret", "a%2fb"] {
		assert!(safe_web_path(path).is_none(), "{path}");
	}
	assert_eq!(safe_web_path("assets/app.wasm"), Some("assets/app.wasm"));
	assert_eq!(web_mime("app.wasm"), "application/wasm");
	assert_eq!(web_mime("app.mjs"), "text/javascript");
}

#[test]
fn cors_origin_is_a_concrete_http_origin() {
	for origin in [
		"*",
		"https://example.com/path",
		"ftp://example.com",
		"https://example.com/?x=1",
	] {
		assert!(validate_cors_origin(Some(origin)).is_err(), "{origin}");
	}
	for origin in ["http://localhost:8080", "https://studio.example/"] {
		assert!(validate_cors_origin(Some(origin)).is_ok(), "{origin}");
	}
}

#[test]
fn control_errors_have_a_stable_secret_safe_shape() {
	let error = ApiError::bad_request("bare-stream-key-and-whip-url");
	let value = serde_json::to_value(error.body).unwrap();
	assert_eq!(value["code"], "invalid_input");
	assert_eq!(value["message"], "the control request is invalid");
	assert!(value.get("field").is_none());
	assert!(!value.to_string().contains("bare-stream-key-and-whip-url"));
}

#[cfg(feature = "openh264")]
/// Build the relay publisher used by codec integration tests.
fn preview(relay: &GuestRelay, claims: Claims) -> (Relay, String) {
	let publish = Claims::default().with_publish([Prefix::all()]);
	let preview = Relay {
		client: relay.settings.clone().init(Default::default()).unwrap(),
		url: relay.dial(&relay.key, publish),
	};
	(preview, token(&relay.key, claims))
}

#[cfg(feature = "openh264")]
fn read_only() -> Claims {
	Claims::default().with_subscribe([Prefix::all()])
}

/// The control API of one engine, authenticated.
#[derive(Clone)]
struct Client(Router);

impl Client {
	fn new(engine: &Engine) -> Self {
		let config = ApiConfig {
			api_token: Some("api-token".into()),
			..ApiConfig::default()
		};
		Self(router(engine.clone(), config).unwrap())
	}

	async fn send(&self, method: &str, path: &str, body: Value) -> Response {
		let request = axum::http::Request::builder()
			.method(method)
			.uri(format!("/api/v1{path}"))
			.header(header::AUTHORIZATION, "Bearer api-token")
			.header(header::CONTENT_TYPE, "application/json")
			.body(Body::from(body.to_string()))
			.unwrap();
		self.0.clone().oneshot(request).await.unwrap()
	}

	/// The JSON answer to a request that must succeed.
	async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
		let response = self.send(method, path, body).await;
		assert_eq!(response.status(), StatusCode::OK, "{method} {path}");
		json_body(response).await
	}

	/// Serve on a real socket and open an authenticated WebSocket to it.
	async fn socket(&self) -> Socket {
		use tungstenite::client::IntoClientRequest as _;
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let app = self.0.clone();
		tokio::spawn(async move { axum::serve(listener, app).await });

		let url = format!("ws://{addr}/api/v1/ws");
		for address in [url.clone(), format!("{url}?token=api-token")] {
			let error = tokio_tungstenite::connect_async(address).await.unwrap_err();
			assert!(
				matches!(&error, tungstenite::Error::Http(response) if response.status() == 401),
				"{error}"
			);
		}
		let mut browser = url.as_str().into_client_request().unwrap();
		browser
			.headers_mut()
			.insert(header::SEC_WEBSOCKET_PROTOCOL, "bearer, api-token".parse().unwrap());
		let (mut socket, response) = tokio_tungstenite::connect_async(browser).await.unwrap();
		assert_eq!(response.headers()[header::SEC_WEBSOCKET_PROTOCOL], "bearer");
		socket.close(None).await.unwrap();
		let mut request = url.into_client_request().unwrap();
		request
			.headers_mut()
			.insert("authorization", "Bearer api-token".parse().unwrap());
		Socket(tokio_tungstenite::connect_async(request).await.unwrap().0)
	}
}

async fn json_body(response: Response) -> Value {
	let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
	serde_json::from_slice(&bytes).unwrap()
}

struct Socket(tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>);

impl Socket {
	async fn send(&mut self, value: Value) {
		self.0
			.send(tungstenite::Message::Text(value.to_string().into()))
			.await
			.unwrap();
	}

	async fn command(&mut self, id: Value, op: &str, params: Value) -> Value {
		self.send(json!({"type":"cmd", "id": id, "op": op, "params": params}))
			.await;
		self.until("the command acknowledgement", |message| message["type"] == "ack")
			.await
	}

	async fn next(&mut self) -> Value {
		let message = self.0.next().await.expect("the socket stays open").unwrap();
		serde_json::from_str(message.to_text().unwrap()).unwrap()
	}

	/// The first message `wanted` accepts.
	async fn until(&mut self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
		kio::clock::timeout(TIMEOUT, async {
			loop {
				let message = self.next().await;
				if wanted(&message) {
					return message;
				}
			}
		})
		.await
		.unwrap_or_else(|_| panic!("no message with {what}"))
	}
}

#[tokio::test]
async fn websocket_commands_return_compact_acknowledgements() {
	kio::clock::host_time();
	let engine = Engine::start(Launch::new(Gpu::noop(), Collection::new()))
		.await
		.unwrap();
	let client = Client::new(&engine);
	let mut socket = client.socket().await;
	let first = socket.next().await;
	assert_eq!(first["type"], "state");
	socket
		.send(json!({"type":"cmd","id":"show-1","op":"patch_show","params":{"framerate":24}}))
		.await;
	let ack = socket
		.until("the command acknowledgement", |message| message["type"] == "ack")
		.await;
	assert_eq!(ack["id"], "show-1");
	assert_eq!(ack["ok"], true);
	assert!(ack.get("collection").is_none());
	assert!(ack["revision"].as_u64().is_some());
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn websocket_commands_reject_aliases_invalid_ids_and_unsupported_conditions() {
	kio::clock::host_time();
	let engine = Engine::start(Launch::new(Gpu::noop(), Collection::new()))
		.await
		.unwrap();
	let client = Client::new(&engine);
	let mut socket = client.socket().await;
	assert_eq!(socket.next().await["type"], "state");

	for (id, op, params) in [
		(json!("alias"), "patch_audio", json!({"source":"clip","patch":{}})),
		(
			json!("both"),
			"add_item",
			json!({
				"top":true,
				"scene":1,
				"item":{"source":"clip","rect":rect(100.)}
			}),
		),
		(json!("condition"), "play", json!({"name":"clip","expected_revision":0})),
	] {
		let ack = socket.command(id, op, params).await;
		assert_eq!(ack["ok"], false, "{op}");
		assert_eq!(ack["error"]["code"], "invalid_input", "{op}");
	}

	let ack = socket
		.command(json!("\u{7}"), "patch_show", json!({"framerate":24}))
		.await;
	assert_eq!(ack["ok"], false);
	assert_eq!(ack["id"], "");
	let ack = socket
		.command(json!("x".repeat(129)), "patch_show", json!({"framerate":24}))
		.await;
	assert_eq!(ack["ok"], false);
	assert_eq!(ack["id"], "");
	for op in ["undo", "redo", "panic"] {
		let ack = socket.command(json!(op), op, json!({"unexpected": true})).await;
		assert_eq!(ack["ok"], false, "{op} accepted unknown params");
		assert_eq!(ack["error"]["code"], "invalid_input", "{op}");
	}
	let ack = socket.command(json!("array"), "undo", json!([])).await;
	assert_eq!(ack["ok"], false);
	assert_eq!(ack["error"]["code"], "invalid_input");
	let ack = socket.command(json!("null"), "cut", Value::Null).await;
	assert_eq!(ack["ok"], false);
	assert_eq!(ack["error"]["code"], "invalid_input");
	socket.send(json!({"type":"cmd", "id":"omitted", "op":"panic"})).await;
	let ack = socket
		.until("the omitted-params acknowledgement", |message| message["type"] == "ack")
		.await;
	assert_eq!(ack["id"], "omitted");
	assert_eq!(ack["ok"], true);

	engine.shutdown().await.unwrap();
}

mod contract;

#[tokio::test]
async fn canonical_wire_samples_have_client_message_shapes() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let snapshot = engine.snapshot();
	let state = serde_json::to_value(WsState {
		kind: "state",
		state: ApiState::from_snapshot(&snapshot),
	})
	.unwrap();
	let tick = serde_json::to_value(WsTick::new(&snapshot)).unwrap();
	let ops = serde_json::to_value(WsOps::new(&snapshot.ops)).unwrap();
	for (value, kind) in [(state, "state"), (tick, "tick"), (ops, "ops")] {
		assert_eq!(value["type"], kind);
		assert!(value.is_object());
	}
	let ack = serde_json::to_value(WsAck {
		kind: "ack",
		id: "contract".into(),
		ok: true,
		revision: Some(snapshot.show.revision),
		ops_revision: Some(snapshot.ops.ops_revision),
		result: Some(json!({"item_id": 1})),
		error: None,
	})
	.unwrap();
	assert_eq!(ack["type"], "ack");
	assert_eq!(ack["result"]["item_id"], 1);
	let error = serde_json::to_value(ApiError::bad_request("contract").body).unwrap();
	assert_eq!(error["code"], "invalid_input");
	let preview = serde_json::to_value(PreviewDescriptor {
		mode: "moq",
		url: "/api/v1/moq",
		program: "program",
		off_air: "off-air",
		frame: "/api/v1/preview/frame",
		token: "ticket".into(),
	})
	.unwrap();
	assert_eq!(preview["url"], "/api/v1/moq");
	let invite = json!({"name":"Grace","generation":0,"link":"https://join.example/#token","expires":1});
	assert_eq!(invite["generation"], 0);
	for source in [
		json!({"kind":"media","path":"clip.mp4"}),
		json!({"kind":"image","path":"logo.png"}),
	] {
		serde_json::from_value::<Source>(source).unwrap();
	}
	engine.shutdown().await.unwrap();
}

#[test]
fn typescript_command_payload_shapes_deserialize_with_server_types() {
	let source = json!({"kind":"media","path":"clip.mp4"});
	let item = json!({"source":"clip","rect":{"x":0.0,"y":0.0,"width":640.0,"height":360.0}});
	let payloads = [
		("create_scene", json!({"name":"Main","index":0})),
		("patch_scene", json!({"id":1,"patch":{"name":"Main"}})),
		("duplicate_scene", json!({"id":1,"name":"Copy","index":1,"gesture":9})),
		("add_item", json!({"scene":1,"item":item})),
		("patch_item", json!({"id":1,"patch":{"visible":false,"gesture":9}})),
		("delete_item", json!({"id":1})),
		("put_source", json!({"name":"clip","source":source,"gesture":9})),
		("delete_source", json!({"name":"clip"})),
		(
			"patch_audio",
			json!({"name":"clip","patch":{"heard":true,"muted":false,"delay":"80ms"}}),
		),
		("patch_show", json!({"width":1280,"height":720,"framerate":30})),
		("take", json!({"id":1})),
		("cut", json!({"id":1})),
		("off_air", json!({"id":1})),
		("play", json!({"name":"clip"})),
		("stop", json!({"name":"clip"})),
		("go_live", json!({"on":false})),
	];
	for (op, params) in payloads {
		let frame: WsCommandFrame =
			serde_json::from_value(json!({"type":"cmd","id":"contract","op":op,"params":params})).unwrap();
		match op {
			"create_scene" => {
				serde_json::from_value::<CreateScene>(frame.params).unwrap();
			}
			"patch_scene" => {
				serde_json::from_value::<WsScenePatchCommand>(frame.params).unwrap();
			}
			"duplicate_scene" => {
				serde_json::from_value::<WsDuplicateCommand>(frame.params).unwrap();
			}
			"add_item" => {
				serde_json::from_value::<WsAddItemCommand>(frame.params).unwrap();
			}
			"patch_item" => {
				serde_json::from_value::<WsItemCommand>(frame.params).unwrap();
			}
			"delete_item" | "take" | "off_air" => {
				serde_json::from_value::<WsSceneCommand>(frame.params).unwrap();
			}
			"put_source" => {
				serde_json::from_value::<WsSourceCommand>(frame.params).unwrap();
			}
			"delete_source" | "play" | "stop" => {
				serde_json::from_value::<WsSourceNameCommand>(frame.params).unwrap();
			}
			"patch_audio" => {
				serde_json::from_value::<WsAudioCommand>(frame.params).unwrap();
			}
			"patch_show" => {
				serde_json::from_value::<ShowPatch>(frame.params).unwrap();
			}
			"cut" => {
				serde_json::from_value::<WsCutCommand>(frame.params).unwrap();
			}
			"go_live" => {
				serde_json::from_value::<WsLiveCommand>(frame.params).unwrap();
			}
			_ => unreachable!(),
		}
	}
}

fn rect(width: f32) -> Value {
	json!({"x": 0.0, "y": 0.0, "width": width, "height": 100.0})
}

/// The ids of `items`, in order.
fn ids(items: &Value) -> Vec<u64> {
	items
		.as_array()
		.unwrap()
		.iter()
		.map(|item| item["id"].as_u64().unwrap())
		.collect()
}

/// Every scene's id with its items' ids.
fn scene_ids(state: &Value) -> Vec<(u64, Vec<u64>)> {
	let scenes = state["collection"]["scenes"].as_array().unwrap();
	scenes
		.iter()
		.map(|scene| (scene["id"].as_u64().unwrap(), ids(&scene["items"])))
		.collect()
}

#[tokio::test]
async fn invalid_edits_leave_show_and_history_unchanged() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let client = Client::new(&engine);
	let state = client.ok("POST", "/scenes", json!({"name":"main", "index":1})).await;
	let scene = format!("/scenes/{}", scene_ids(&state)[0].0);
	client.ok("PATCH", &scene, json!({"index":1})).await;
	client
		.ok("PUT", "/sources/cam", json!({"kind":"broadcast","path":"cam"}))
		.await;
	let items = format!("{scene}/items");
	let added = client
		.ok("POST", &items, json!({"source":"cam","rect":rect(100.)}))
		.await;
	let item = format!("/items/{}", added["item_id"]);
	let before = &added["state"];
	let duplicate_name = before["collection"]["scenes"][0]["name"].clone();
	let duplicate = client.send("POST", "/scenes", json!({"name": duplicate_name})).await;
	assert_eq!(duplicate.status(), StatusCode::CONFLICT);
	let duplicate_error = json_body(duplicate).await;
	assert_eq!(duplicate_error["error"]["code"], "conflict");
	let typo = json!({"source":"cam","rect":rect(100.),"visble":false});
	for (method, path, body) in [
		("POST", "/scenes", json!({"name":"typo","indx":0})),
		("PATCH", &scene, json!({"nme":"typo"})),
		("POST", &items, typo.clone()),
		("POST", "/top/items", typo),
		("PATCH", &item, json!({"visble":false})),
		("PATCH", "/audio/cam", json!({"mute":true})),
		(
			"PATCH",
			"/show",
			json!({"canvas":{"width":1280,"height":720,"framerate":30}}),
		),
		(
			"PUT",
			"/sources/cam",
			json!({"kind":"broadcast","path":"cam","typo":true}),
		),
		("POST", "/guests/invite", json!({"name":"guest","typo":true})),
		("POST", "/destinations", json!({"typo":true})),
		("PATCH", "/destinations/missing", json!({"typo":true})),
		("POST", "/scenes", json!({"name":"past end","index":3})),
		("PATCH", &scene, json!({"name":"renamed","index":2})),
		("PATCH", &item, json!({"visible":false,"index":1})),
		("PATCH", "/show?expected_revison=0", json!({"width":1280})),
		("PATCH", "/show?gesture=1", json!({"width":1280})),
	] {
		let expected = if method == "POST" && body.get("index") == Some(&json!(3))
			|| method == "PATCH"
				&& (body.get("name") == Some(&json!("renamed")) || body.get("visible") == Some(&json!(false)))
		{
			StatusCode::CONFLICT
		} else {
			StatusCode::BAD_REQUEST
		};
		let response = client.send(method, path, body).await;
		assert_eq!(response.status(), expected, "{method} {path}");
	}
	let after = client.ok("GET", "/state", Value::Null).await;
	for key in ["revision", "collection", "undo", "redo"] {
		assert_eq!(after[key], before[key], "{key}");
	}
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn item_edits_undo_and_redo_keep_ids() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let client = Client::new(&engine);
	let text = serde_json::to_value(Source::Text(moq_scene::Text::new("Hello").unwrap())).unwrap();
	client.ok("PUT", "/sources/title", text).await;
	let state = client.ok("POST", "/scenes", json!({"name": "main"})).await;
	let scene = scene_ids(&state).last().unwrap().0;
	let mut items = Vec::new();
	for _ in 0..2 {
		let item = json!({"source": "title", "rect": rect(100.0)});
		let added = client.ok("POST", &format!("/scenes/{scene}/items"), item).await;
		items.push(added["item_id"].as_u64().unwrap());
	}
	let before = client.ok("GET", "/state", Value::Null).await;
	let kept = scene_ids(&before);
	assert_eq!(kept.last().unwrap(), &(scene, items.clone()));

	let first = |state: &Value| state["collection"]["scenes"].as_array().unwrap().last().unwrap()["items"][0].clone();
	let edit = json!({"rect": rect(50.0), "visible": false});
	let edited = client.ok("PATCH", &format!("/items/{}", items[0]), edit).await;
	assert_eq!(scene_ids(&edited), kept);
	assert_eq!(first(&edited)["rect"]["width"], 50.0);
	assert_eq!(first(&edited)["visible"], false);

	let undone = client.ok("POST", "/undo", Value::Null).await;
	assert_eq!(scene_ids(&undone), kept);
	assert_eq!(first(&undone), first(&before));

	let redone = client.ok("POST", "/redo", Value::Null).await;
	assert_eq!(scene_ids(&redone), kept);
	assert_eq!(first(&redone), first(&edited));

	// Each future can enqueue before any of the actor's replies arrive.
	// A reorder and a rename must not invalidate the other targets.
	let a = format!("/items/{}", items[0]);
	let b = format!("/items/{}", items[1]);
	let target = format!("/scenes/{scene}");
	let take = format!("{target}/take");
	let other = format!("/scenes/{}", kept[0].0);
	tokio::join!(
		client.ok("PATCH", &a, json!({"index":1, "visible":true})),
		client.ok("PATCH", &a, json!({"locked":true})),
		client.ok("PATCH", &b, json!({"rect":rect(72.)})),
		client.ok("PATCH", &target, json!({"name":"renamed"})),
		client.ok("PATCH", &other, json!({"name":"other"})),
		client.ok("POST", &take, Value::Null),
	);
	let state = client.ok("GET", "/state", Value::Null).await;
	let scenes = &state["collection"]["scenes"];
	assert_eq!(scenes[0]["name"], "other");
	assert_eq!(scenes[1]["name"], "renamed");
	assert_eq!(state["program_scene"], scene);
	assert_eq!(ids(&scenes[1]["items"]), [items[1], items[0]]);
	assert_eq!(scenes[1]["items"][0]["rect"]["width"], 72.);
	assert_eq!(scenes[1]["items"][1]["locked"], true);
	assert_eq!(scenes[1]["items"][1]["visible"], true);

	// Two writers opt into a strict compare-and-set on the same revision.
	let revision = state["revision"].as_u64().unwrap();
	let path = format!("{a}?expected_revision={revision}");
	let (left, right) = tokio::join!(
		client.send("PATCH", &path, json!({"rect":rect(32.)})),
		client.send("PATCH", &path, json!({"rect":rect(48.)})),
	);
	let mut statuses = [left.status(), right.status()];
	statuses.sort();
	assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
	assert_eq!(engine.snapshot().show.revision, revision + 1);
	let undone = client.ok("POST", "/undo", Value::Null).await;
	assert_eq!(undone["collection"], state["collection"]);
	let missing = client.send("POST", "/scenes/999999/take", Value::Null).await;
	assert_eq!(missing.status(), StatusCode::NOT_FOUND);
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn top_items_are_created_restacked_and_deleted() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let client = Client::new(&engine);
	let text = serde_json::to_value(Source::Text(moq_scene::Text::new("Hello").unwrap())).unwrap();
	client.ok("PUT", "/sources/title", text).await;
	let item = json!({"source": "title", "rect": rect(100.0)});
	let bottom = client.ok("POST", "/top/items", item.clone()).await["item_id"]
		.as_u64()
		.unwrap();
	let added = client.ok("POST", "/top/items", item).await;
	let above = added["item_id"].as_u64().unwrap();
	assert_eq!(ids(&added["state"]["collection"]["top"]), [bottom, above]);

	let state = client
		.ok("PATCH", &format!("/items/{bottom}"), json!({"index": 1}))
		.await;
	assert_eq!(ids(&state["collection"]["top"]), [above, bottom]);
	let state = client.ok("DELETE", &format!("/items/{above}"), Value::Null).await;
	assert_eq!(ids(&state["collection"]["top"]), [bottom]);

	let web = tempfile::tempdir().unwrap();
	let config = ApiConfig {
		api_token: Some("api-token".into()),
		web_dir: Some(web.path().into()),
		..Default::default()
	};
	let path = format!("/top/items/{bottom}");
	for client in [client, Client(router(engine.clone(), config).unwrap())] {
		for (method, body) in [("PATCH", json!({"index": 0})), ("DELETE", Value::Null)] {
			let response = client.send(method, &path, body).await;
			assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method}");
		}
	}
	engine.shutdown().await.unwrap();
}

/// The steps of one drag undo at once, and another drag on its own.
#[tokio::test]
async fn edits_sharing_a_gesture_undo_together() {
	let (engine, _) = start_manual(Launch::new(Gpu::noop(), Collection::new())).await;
	let client = Client::new(&engine);
	let clip = json!({"kind": "broadcast", "path": "cam"});
	let state = client.ok("PUT", "/sources/cam", clip).await;
	let scene = scene_ids(&state)[0].0;
	let item = json!({"source": "cam", "rect": rect(100.0)});
	let added = client.ok("POST", &format!("/scenes/{scene}/items"), item).await;
	let path = format!("/items/{}", added["item_id"]);
	let width = |state: &Value| state["collection"]["scenes"][0]["items"][0]["rect"]["width"].clone();

	for (gesture, sizes) in [(1, [110.0, 120.0, 130.0]), (2, [140.0, 150.0, 160.0])] {
		for size in sizes {
			let step = json!({"rect": rect(size), "gesture": gesture});
			client.ok("PATCH", &path, step).await;
		}
	}
	assert_eq!(width(&client.ok("POST", "/undo", Value::Null).await), 130.0);
	assert_eq!(width(&client.ok("POST", "/undo", Value::Null).await), 100.0);

	for gain in [0.9, 0.8, 0.7] {
		let step = json!({"gain": gain, "gesture": 3});
		client.ok("PATCH", "/audio/cam", step).await;
	}
	let undone = client.ok("POST", "/undo", Value::Null).await;
	let gain = undone["collection"]["audio"]["cam"]["gain"].as_f64().unwrap_or(1.0);
	assert_eq!(gain, 1.0, "{undone}");
	engine.shutdown().await.unwrap();
}

/// A source nothing places still has a size and a picture for the producer page.
#[tokio::test]
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn thumbnails_show_unplaced_sources_and_scenes() {
	let dir = tempfile::tempdir().unwrap();
	let image = dir.path().join("portrait.jpg");
	let file = std::fs::File::create(&image).unwrap();
	jpeg_encoder::Encoder::new(file, 85)
		.encode(&[0; 3 * 4 * 8], 4, 8, jpeg_encoder::ColorType::Rgb)
		.unwrap();
	let mut launch = Launch::new(Gpu::new().await.unwrap(), Collection::new());
	launch.media_dir = Some(dir.path().into());
	let engine = Engine::start(launch).await.unwrap();
	let client = Client::new(&engine);
	let response = client.send("GET", "/preview/frame", Value::Null).await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
	// An unplaced image completes its driver without a thumbnail request.
	client
		.ok(
			"PUT",
			"/sources/portrait",
			json!({"kind":"image", "path":"portrait.jpg"}),
		)
		.await;
	let mut samples = engine.subscribe();
	kio::clock::timeout(
		TIMEOUT,
		samples.wait_for(|s| s.sources["portrait"].size == Some((4, 8)) && s.source_tasks == 0),
	)
	.await
	.expect("image decoded and task reaped")
	.unwrap();
	let state = client.ok("GET", "/state", Value::Null).await;
	assert_eq!(state["sources"]["portrait"]["width"], 4);
	assert_eq!(state["sources"]["portrait"]["height"], 8);
	let text = serde_json::to_value(Source::Text(moq_scene::Text::new("Hello").unwrap())).unwrap();
	let state = client.ok("PUT", "/sources/title", text).await;
	assert!(state["sources"]["title"]["width"].as_u64().unwrap() > 0, "{state}");
	for index in 1..4 {
		client
			.ok(
				"PUT",
				&format!("/sources/title-{index}"),
				serde_json::to_value(Source::Text(moq_scene::Text::new("Hello").unwrap())).unwrap(),
			)
			.await;
	}
	client
		.ok(
			"PUT",
			"/sources/offline",
			json!({"kind": "broadcast", "path": "nobody"}),
		)
		.await;
	let scene = scene_ids(&state)[0].0;
	let paths = (0..4)
		.map(|index| {
			let name = if index == 0 {
				"title".to_owned()
			} else {
				format!("title-{index}")
			};
			format!("/sources/{name}/frame")
		})
		.collect::<Vec<_>>();
	let responses =
		futures_util::future::join_all(paths.iter().map(|path| client.send("GET", path, Value::Null))).await;
	for (path, response) in paths.iter().zip(responses) {
		assert_eq!(response.status(), StatusCode::OK, "{path}");
	}

	for path in ["/sources/title/frame".to_owned(), format!("/scenes/{scene}/frame")] {
		let response = kio::clock::timeout(TIMEOUT, async {
			loop {
				let response = client.send("GET", &path, Value::Null).await;
				if response.status() != StatusCode::NO_CONTENT {
					return response;
				}
			}
		})
		.await
		.expect("the picture arrives");
		assert_eq!(response.status(), StatusCode::OK, "{path}");
		assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
		let jpeg = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
		assert!(jpeg.starts_with(&[0xff, 0xd8]), "{path}");
		let cached = client.send("GET", &path, Value::Null).await;
		assert_eq!(cached.status(), StatusCode::OK, "cached {path}");
		assert_eq!(
			axum::body::to_bytes(cached.into_body(), usize::MAX).await.unwrap(),
			jpeg
		);
		if path == "/sources/title/frame" {
			client
				.ok(
					"PUT",
					"/sources/title",
					serde_json::to_value(Source::Text(moq_scene::Text::new("Updated").unwrap())).unwrap(),
				)
				.await;
			let updated = kio::clock::timeout(TIMEOUT, async {
				loop {
					let response = client.send("GET", &path, Value::Null).await;
					if response.status() == StatusCode::OK {
						let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
						if bytes != jpeg {
							return bytes;
						}
					}
				}
			})
			.await
			.expect("the changed thumbnail arrives");
			assert!(updated.starts_with(&[0xff, 0xd8]), "{path}");
		}
	}
	let waiting = client.send("GET", "/sources/offline/frame", Value::Null).await;
	assert_eq!(waiting.status(), StatusCode::NO_CONTENT);
	for path in ["/sources/missing/frame", "/scenes/999999/frame"] {
		let missing = client.send("GET", path, Value::Null).await;
		assert_eq!(missing.status(), StatusCode::NOT_FOUND, "{path}");
	}
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn media_sources_play_and_stop() {
	let dir = tempfile::tempdir().unwrap();
	let tone = include_bytes!("../../../moq-scene/src/test_data/tone.webm");
	std::fs::write(dir.path().join("tone.webm"), tone).unwrap();
	let mut launch = Launch::new(Gpu::noop(), Collection::new());
	launch.media_dir = Some(dir.path().into());
	launch.destinations = Some(dir.path().join("destinations.toml"));
	let (engine, _) = start_manual(launch).await;
	let client = Client::new(&engine);
	let source = Source::Media {
		path: "tone.webm".parse().unwrap(),
		looping: true,
		restart: false,
	};
	let state = client
		.ok("PUT", "/sources/tone", serde_json::to_value(source).unwrap())
		.await;
	let play = state["sources"]["tone"]["playback"]["play"].as_u64().unwrap();
	let initial_ops = state["ops_revision"].as_u64().unwrap();

	let state = client.ok("POST", "/sources/tone/stop", Value::Null).await;
	assert!(state["ops_revision"].as_u64().unwrap() > initial_ops);
	let playback = &state["sources"]["tone"]["playback"];
	assert_eq!(playback["stopped"], true);
	assert!(playback["ended_ms_ago"].is_u64(), "{playback}");

	let state = client.ok("POST", "/sources/tone/play", Value::Null).await;
	assert!(state["ops_revision"].as_u64().unwrap() > initial_ops);
	let playback = &state["sources"]["tone"]["playback"];
	assert_eq!(playback["stopped"], false);
	assert_eq!(playback["play"], play + 1);
	assert!(playback["ended_ms_ago"].is_null(), "{playback}");

	let missing = client.send("POST", "/sources/missing/play", Value::Null).await;
	assert_eq!(missing.status(), StatusCode::NOT_FOUND);
	for (method, path, body) in [
		("POST", "/sources/missing/stop", Value::Null),
		("DELETE", "/sources/missing", Value::Null),
		("PATCH", "/audio/missing", json!({})),
	] {
		let response = client.send(method, path, body).await;
		assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
	}
	let before_destination = client.ok("GET", "/state", Value::Null).await;
	let mut socket = client.socket().await;
	assert_eq!(socket.next().await["type"], "state");
	let destination = client
		.ok(
			"POST",
			"/destinations",
			json!({"kind":"rtmp", "url":"rtmp://example.test/live", "stream_key":"key", "enabled":false}),
		)
		.await;
	assert_eq!(destination["revision"], before_destination["revision"]);
	assert!(destination["ops_revision"].as_u64().unwrap() > before_destination["ops_revision"].as_u64().unwrap());
	let ops = socket
		.until("the destination ops update", |message| {
			message["type"] == "ops" && message["ops_revision"] == destination["ops_revision"]
		})
		.await;
	assert!(ops.get("collection").is_none());
	assert!(ops.get("revision").is_none());
	let id = destination["destinations"][0]["id"].as_str().unwrap();
	let removed = client.send("DELETE", &format!("/destinations/{id}"), Value::Null).await;
	assert_eq!(removed.status(), StatusCode::OK);
	let removed = json_body(removed).await;
	assert_eq!(removed["revision"], before_destination["revision"]);
	assert!(removed["ops_revision"].as_u64().unwrap() > destination["ops_revision"].as_u64().unwrap());
	engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn websocket_delivers_the_state_and_source_status_changes() {
	kio::clock::host_time();
	let origin = moq_tokio::origin::spawn();
	let (collection, _, _) = crate::engine::tests::lifecycle_collection();
	let mut launch = Launch::new(Gpu::noop(), collection);
	launch.origin = Some(origin.consume());
	let engine = Engine::start(launch).await.unwrap();
	let client = Client::new(&engine);
	let mut socket = client.socket().await;

	let first = kio::clock::timeout(TIMEOUT, socket.next()).await.unwrap();
	assert_eq!(first["type"], "state");
	assert_eq!(first["version"], 1);
	assert_eq!(first["collection"]["scenes"].as_array().unwrap().len(), 2);

	let show = engine.subscribe_show();
	let steady = show.borrow().clone();
	let mut samples = engine.subscribe();
	let mut pts = None;
	for _ in 0..3 {
		let sample = kio::clock::timeout(TIMEOUT, samples.wait_for(|s| s.video_pts != pts))
			.await
			.expect("video advances")
			.unwrap();
		pts = sample.video_pts;
		assert!(Arc::ptr_eq(&steady, &sample.show));
		assert!(Arc::ptr_eq(&steady.collection, &sample.show.collection));
		assert!(!show.has_changed().unwrap());
	}
	let tick = kio::clock::timeout(TIMEOUT, socket.next()).await.unwrap();
	assert_eq!(tick["type"], "tick");
	assert_eq!(tick["revision"], first["revision"]);
	assert!(tick.get("collection").is_none());

	let is = |status: &'static str| move |message: &Value| message["sources"]["guest"]["status"] == status;
	socket.until("the guest offline", is("offline")).await;
	let guest = origin
		.route("guest/camera.hang", moq_net::origin::RouteOptions::hidden())
		.unwrap();
	let mut broadcast = guest.broadcast().clone();
	let _catalog = moq_mux::catalog::Producer::new(&mut broadcast, Default::default()).unwrap();
	guest.announce().unwrap();
	socket.until("the guest live", is("live")).await;
	drop((guest, broadcast, _catalog));
	socket.until("the guest offline again", is("offline")).await;

	let edited = client.ok("PATCH", "/show", json!({"framerate": 24})).await;
	let state = socket
		.until("the edit", |message| message["revision"] == edited["revision"])
		.await;
	assert_eq!(state["type"], "state", "a revision arrives whole before its ticks");
	assert_eq!(state["collection"], edited["collection"]);
	engine.shutdown().await.unwrap();
}

/// A panic halfway through a fade arrives as one revision, with nothing half done before it.
#[cfg(feature = "openh264")]
#[tokio::test]
async fn websocket_delivers_panic_mid_transition_as_one_revision() {
	kio::clock::host_time();
	let (mut collection, _, second) = crate::engine::tests::lifecycle_collection();
	let mut draft = collection.draft("Set up test");
	draft.set_canvas(Canvas::default()).unwrap();
	collection.apply(&draft.finish().unwrap()).unwrap();
	let engine = Engine::start(Launch::new(Gpu::noop(), collection)).await.unwrap();
	let client = Client::new(&engine);
	let mut socket = client.socket().await;
	client.ok("POST", "/live/start", Value::Null).await;
	socket.until("the show live", |message| message["live"] == "live").await;

	let path = format!("/scenes/{}/take", second.as_u64());
	let taken = client.ok("POST", &path, Value::Null).await;
	let fading = socket
		.until("the take", |message| {
			message["type"] == "state" && message["revision"] == taken["revision"]
		})
		.await;
	assert_eq!(fading["program_scene"], second.as_u64());
	assert_eq!(fading["collection"]["top"][0]["visible"], true);
	for guest in ["guest", "caller"] {
		assert_eq!(fading["sources"][guest]["heard"], true, "{guest}");
		assert_eq!(fading["sources"][guest]["muted"], false, "{guest}");
	}

	let panicked = client.ok("POST", "/panic", Value::Null).await;
	let before = taken["revision"].as_u64().unwrap();
	assert_eq!(panicked["revision"], before + 1);
	let next = socket
		.until("the panic", |message| message["revision"].as_u64().unwrap() > before)
		.await;
	assert_eq!(next["type"], "state");
	assert_eq!(next["revision"], before + 1);
	assert_eq!(next["program_scene"], Value::Null);
	assert_eq!(next["collection"]["top"][0]["visible"], false);
	for guest in ["guest", "caller"] {
		assert_eq!(next["sources"][guest]["heard"], false, "{guest}");
		assert_eq!(next["sources"][guest]["muted"], true, "{guest}");
	}
	assert_eq!(next["live"], "live");
	engine.shutdown().await.unwrap();
}

#[cfg(feature = "openh264")]
mod outputs;
#[cfg(feature = "openh264")]
mod room;
