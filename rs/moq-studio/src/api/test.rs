use futures_util::{SinkExt as _, StreamExt as _};
use moq_auth::{Claims, Permissions, Prefix, Prefixes};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite;
use tower::ServiceExt;

use super::*;
use crate::engine::{Gpu, Launch};
use crate::guests::tests::{Relay as GuestRelay, token};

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
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn router_enforces_authentication_and_builds_axum_routes() {
	let gpu = crate::engine::Gpu::new().await.unwrap();
	let engine = Engine::start(crate::engine::Launch::new(gpu, Collection::new()))
		.await
		.unwrap();
	let mut config = ApiConfig {
		api_token: Some("api-token".into()),
		preview_token: Some("preview-token".into()),
		preview_url: Some("https://relay.example/show.preview/program?jwt=publish-secret".into()),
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
	let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
		.await
		.unwrap();
	let preview: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
	assert_eq!(preview["mode"], "moq");
	assert!(!preview.to_string().contains("publish-secret"));
	let response = app
		.clone()
		.oneshot(
			axum::http::Request::get("/api/v1/preview/frame")
				.header(header::AUTHORIZATION, "Bearer preview-token")
				.body(Body::empty())
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");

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

	let source = serde_json::to_vec(&Source::Text(moq_scene::Text::new("Hello"))).unwrap();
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
fn api_tokens_fit_one_websocket_protocol_but_preview_grants_can_be_longer() {
	let mut config = ApiConfig {
		preview_token: Some("a".repeat(512)),
		..Default::default()
	};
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
fn api_and_preview_credentials_can_read_private_preview() {
	let config = ApiConfig {
		preview_token: Some("preview-secret".into()),
		preview_url: Some("https://relay.example/hidden".into()),
		..ApiConfig::default()
	};
	assert!(private_preview_allowed(Credential::Api, &config));
	assert!(private_preview_allowed(Credential::Preview, &config));
}

#[test]
fn private_preview_requires_an_isolated_read_grant() {
	let read_only = moq_net::auth::Grant::default().with_subscribe(moq_net::Prefixes::all());
	assert!(private_preview_grant(&read_only));

	let mut publish = read_only.clone();
	publish.publish = moq_net::Prefixes::all();
	assert!(!private_preview_grant(&publish));

	let mut broad = read_only;
	broad.listen = moq_net::Prefixes::all();
	assert!(!private_preview_grant(&broad));
}

#[test]
fn preview_token_cannot_reuse_a_publish_credential() {
	let url: url::Url = "https://relay.example/show?jwt=publish-secret".parse().unwrap();
	assert!(!preview_token_is_distinct(&url, "publish-secret"));
	assert!(preview_token_is_distinct(&url, "preview-secret"));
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
fn relay_target_discards_publish_credentials() {
	let url: url::Url = "https://publish:secret@relay.example/show?jwt=credential"
		.parse()
		.unwrap();
	let target = crate::relay_target(&url);
	assert_eq!(target.as_str(), "https://relay.example/show");
}

#[test]
fn preview_url_redaction_removes_credentials_from_query_and_userinfo() {
	let url = redact_preview_url("https://user:pass@relay.example/room?token=publish-secret&keep=yes").unwrap();
	assert_eq!(url, "https://relay.example/room?keep=yes");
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
fn control_errors_have_a_stable_secret_safe_shape() {
	let error = ApiError::bad_request("bare-stream-key-and-whip-url");
	let value = serde_json::to_value(error.body).unwrap();
	assert_eq!(value["code"], "invalid_input");
	assert_eq!(value["message"], "the control request is invalid");
	assert!(value.get("field").is_none());
	assert!(!value.to_string().contains("bare-stream-key-and-whip-url"));
}

/// A stand-in for the engine's hidden program publication.
fn program() -> (moq_net::origin::Producer, moq_net::origin::Route) {
	let origin = moq_tokio::origin::spawn();
	let publication = origin
		.route(PREVIEW_PATH, moq_net::origin::RouteOptions::hidden())
		.unwrap();
	publication.announce().unwrap();
	(origin, publication)
}

/// The preview relay the studio dials, whose credential publishes to the room, and a token there
/// for `claims`.
fn preview(relay: &GuestRelay, claims: Claims) -> (Relay, String) {
	let publish = Claims::default().with_publish([Prefix::all()]);
	let preview = Relay {
		client: relay.settings.clone().init(Default::default()).unwrap(),
		url: relay.dial(&relay.key, publish),
	};
	(preview, token(&relay.key, claims))
}

fn read_only() -> Claims {
	Claims::default().with_subscribe([Prefix::all()])
}

/// What `GET /api/v1/preview` answers while `published` holds what it does.
async fn preview_json(published: &watch::Receiver<Option<PreviewDescriptor>>) -> Value {
	let config = ApiConfig {
		preview_token: Some("preview-token".into()),
		..ApiConfig::default()
	};
	let descriptor = published.borrow().clone();
	json_body(preview_response(descriptor, Credential::Api, &config)).await
}

/// Run a session that must not publish, returning why.
async fn refused(relay: &Relay, token: &str) -> String {
	let (origin, _program) = program();
	let (tx, rx) = watch::channel(None);
	let error = kio::clock::timeout(TIMEOUT, preview_session(&origin.consume(), relay, token, None, &tx))
		.await
		.expect("the session is refused")
		.expect_err("the session is refused");
	assert!(!rx.has_changed().unwrap(), "the preview was advertised");
	assert_eq!(
		preview_json(&rx).await,
		json!({"mode": "frame", "url": "/api/v1/preview/frame"})
	);
	format!("{error:#}")
}

/// Anyone may read the preview, by a rule naming it alone, so it is never published.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_reads_keep_the_preview_on_jpeg() {
	for subscribe in ["show/guests/program", "show", ""] {
		let subscribe: Prefixes = [subscribe.parse().unwrap()].into_iter().collect();
		let relay = GuestRelay::start_public(Permissions::new(Prefixes::new(), subscribe)).await;
		let (preview, token) = preview(&relay, read_only());
		let error = refused(&preview, &token).await;
		assert!(error.contains("permits unauthenticated reads"), "{error}");
	}
}

/// A relay that cannot be reached does not prove its reads are closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_relay_keeps_the_preview_on_jpeg() {
	moq_tokio::crypto::install_default();
	// Holds the port and never answers.
	let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
	let mut settings = moq_tokio::connect::Config::default();
	settings.timeout = Some(Duration::from_secs(1).into());
	let relay = Relay {
		client: settings.init(Default::default()).unwrap(),
		url: format!("https://{}/show", silent.local_addr().unwrap())
			.parse()
			.unwrap(),
	};
	let error = refused(&relay, "preview-token").await;
	assert!(error.contains("cannot tell"), "{error}");
}

/// A token that may publish, alone or beside reading, or that nobody signed is no preview token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_that_is_not_read_only_keeps_the_preview_on_jpeg() {
	let relay = GuestRelay::start().await;
	let publish = Claims::default().with_publish([Prefix::all()]);
	for claims in [publish.clone(), publish.with_subscribe([Prefix::all()])] {
		let (preview, token) = preview(&relay, claims);
		let error = refused(&preview, &token).await;
		assert!(error.contains("isolated read grant"), "{error}");
	}
	let (preview, _) = preview(&relay, read_only());
	let error = refused(&preview, "forged").await;
	assert!(error.contains("token was refused"), "{error}");
}

/// The preview token alone reads the program where the descriptor says, whether the relay refuses
/// anonymous sessions or lets them read elsewhere, until the relay goes away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_private_preview_is_advertised_until_the_relay_is_lost() {
	let lobby: Prefixes = ["show/guests/lobby".parse().unwrap()].into_iter().collect();
	for public in [Permissions::default(), Permissions::new(Prefixes::new(), lobby)] {
		let relay = GuestRelay::start_public(public).await;
		let (preview, token) = preview(&relay, read_only());
		let (origin, _program) = program();
		let (tx, mut rx) = watch::channel(None);
		let session = {
			let (preview, token) = (preview.clone(), token.clone());
			tokio::spawn(async move { preview_session(&origin.consume(), &preview, &token, None, &tx).await })
		};
		kio::clock::timeout(TIMEOUT, rx.wait_for(Option::is_some))
			.await
			.expect("the preview is advertised")
			.unwrap();
		let response = preview_json(&rx).await;
		assert_eq!(response["mode"], "moq");
		assert_eq!(response["token"], token.as_str());
		assert!(!response["url"].as_str().unwrap().contains("jwt"), "{response}");

		let mut url: url::Url = response["url"].as_str().unwrap().parse().unwrap();
		url.query_pairs_mut().append_pair("jwt", &token);
		let read = moq_tokio::origin::spawn();
		let watched = read.consume();
		let _viewer = preview.client.clone().with_subscriber(read).connect(url).await.unwrap();
		kio::clock::timeout(TIMEOUT, watched.follow("", None).unwrap().available())
			.await
			.expect("the program reaches the viewer")
			.unwrap()
			.expect("an instance");

		relay.stop.start();
		kio::clock::timeout(TIMEOUT, session)
			.await
			.expect("the session ends with the relay")
			.unwrap()
			.expect_err("the relay is gone");
		assert_eq!(preview_json(&rx).await["mode"], "frame");
	}
}

/// The control API of one engine, authenticated.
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
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn websocket_commands_return_compact_acknowledgements() {
	let engine = Engine::start(Launch::new(Gpu::new().await.unwrap(), Collection::new()))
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
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn invalid_edits_leave_show_and_history_unchanged() {
	let engine = Engine::start(Launch::new(Gpu::new().await.unwrap(), Collection::new()))
		.await
		.unwrap();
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
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn item_edits_undo_and_redo_keep_ids() {
	let engine = Engine::start(Launch::new(Gpu::new().await.unwrap(), Collection::new()))
		.await
		.unwrap();
	let client = Client::new(&engine);
	let text = serde_json::to_value(Source::Text(moq_scene::Text::new("Hello"))).unwrap();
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
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn top_items_are_created_restacked_and_deleted() {
	let engine = Engine::start(Launch::new(Gpu::new().await.unwrap(), Collection::new()))
		.await
		.unwrap();
	let client = Client::new(&engine);
	let text = serde_json::to_value(Source::Text(moq_scene::Text::new("Hello"))).unwrap();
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
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn edits_sharing_a_gesture_undo_together() {
	let engine = Engine::start(Launch::new(Gpu::new().await.unwrap(), Collection::new()))
		.await
		.unwrap();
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
	let text = serde_json::to_value(Source::Text(moq_scene::Text::new("Hello"))).unwrap();
	let state = client.ok("PUT", "/sources/title", text).await;
	assert!(state["sources"]["title"]["width"].as_u64().unwrap() > 0, "{state}");
	for index in 1..4 {
		client
			.ok(
				"PUT",
				&format!("/sources/title-{index}"),
				serde_json::to_value(Source::Text(moq_scene::Text::new("Hello"))).unwrap(),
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
					serde_json::to_value(Source::Text(moq_scene::Text::new("Updated"))).unwrap(),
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
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn media_sources_play_and_stop() {
	let dir = tempfile::tempdir().unwrap();
	let tone = include_bytes!("../../../moq-scene/src/test_data/tone.webm");
	std::fs::write(dir.path().join("tone.webm"), tone).unwrap();
	let mut launch = Launch::new(Gpu::new().await.unwrap(), Collection::new());
	launch.media_dir = Some(dir.path().into());
	let engine = Engine::start(launch).await.unwrap();
	let client = Client::new(&engine);
	let source = Source::Media {
		path: "tone.webm".into(),
		looping: true,
		restart: false,
	};
	let state = client
		.ok("PUT", "/sources/tone", serde_json::to_value(source).unwrap())
		.await;
	let play = state["sources"]["tone"]["playback"]["play"].as_u64().unwrap();

	let state = client.ok("POST", "/sources/tone/stop", Value::Null).await;
	let playback = &state["sources"]["tone"]["playback"];
	assert_eq!(playback["stopped"], true);
	assert!(playback["ended_ms_ago"].is_u64(), "{playback}");

	let state = client.ok("POST", "/sources/tone/play", Value::Null).await;
	let playback = &state["sources"]["tone"]["playback"];
	assert_eq!(playback["stopped"], false);
	assert_eq!(playback["play"], play + 1);
	assert!(playback["ended_ms_ago"].is_null(), "{playback}");

	let missing = client.send("POST", "/sources/missing/play", Value::Null).await;
	assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
	engine.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires software Vulkan; run by just render-sw"]
async fn websocket_delivers_the_state_and_source_status_changes() {
	let origin = moq_tokio::origin::spawn();
	let (collection, _, _) = crate::engine::tests::lifecycle_collection();
	let mut launch = Launch::new(Gpu::new().await.unwrap(), collection);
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
#[ignore = "requires software Vulkan and the OpenH264 encoder; run by just render-sw"]
async fn websocket_delivers_panic_mid_transition_as_one_revision() {
	let (mut collection, _, second) = crate::engine::tests::lifecycle_collection();
	let mut draft = collection.draft("Set up test");
	draft.set_canvas(Canvas::default()).unwrap();
	collection.apply(&draft.finish().unwrap()).unwrap();
	let engine = Engine::start(Launch::new(Gpu::new().await.unwrap(), collection))
		.await
		.unwrap();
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
