//! Authenticated HTTP and WebSocket control surface for the headless mixer.
//!
//! The router is deliberately an adapter over [`crate::engine::Engine`].  It
//! never mutates a collection directly and never exposes relay credentials.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Extension, FromRequest, FromRequestParts, Path, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, patch, post, put};
use axum::{Json, Router};
use moq_scene::{
	Audio, Canvas, Collection, Crop, Filter, Id, Item, LayerId, Rect, Scene, SceneId, Shape, Source, Thumbnail,
	Transition,
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tokio::sync::watch;
use tower_http::cors::CorsLayer;

use crate::engine::edit::{AudioPatch, CreateScene, ItemPatch, Mutation, Rejected, ScenePatch, ShowPatch};
use crate::engine::{
	Command, Engine, HealthSnapshot, LiveState, PlaybackState, Relay, SourceSnapshot, TelemetrySnapshot,
};
use crate::retry::Retry;

mod guests;
mod outputs;

/// Maximum JSON mutation body accepted by the control API.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// Maximum number of simultaneous WebSocket control sessions.
pub const MAX_WS_CLIENTS: usize = 32;
/// The program publication, relative to the preview relay's path.
const PREVIEW_PATH: &str = "program";

/// HTTP server configuration.
#[derive(Clone)]
pub struct ApiConfig {
	pub listen: SocketAddr,
	pub api_token: Option<String>,
	pub preview_token: Option<String>,
	pub tls_cert: Option<PathBuf>,
	pub tls_key: Option<PathBuf>,
	pub allow_insecure_http: bool,
	pub cors_origin: Option<String>,
	pub web_dir: Option<PathBuf>,
	/// An already-authorized hidden preview URL. The relay/session owner must
	/// set this only after verifying the dedicated preview grant. The actor
	/// never invents or signs this URL. In its absence the safe JPEG mode is
	/// advertised.
	pub preview_url: Option<String>,
	pub preview_broadcast: Option<String>,
	/// Optional relay connection used to publish the hidden `program` route
	/// for the producer preview. The connection is withdrawn on disconnect.
	pub preview_relay: Option<Relay>,
}

impl Default for ApiConfig {
	fn default() -> Self {
		Self {
			listen: SocketAddr::from(([127, 0, 0, 1], 8080)),
			api_token: None,
			preview_token: None,
			tls_cert: None,
			tls_key: None,
			allow_insecure_http: false,
			cors_origin: None,
			web_dir: None,
			preview_url: None,
			preview_broadcast: None,
			preview_relay: None,
		}
	}
}

impl ApiConfig {
	fn loopback(&self) -> bool {
		self.listen.ip().is_loopback()
	}

	/// Validate transport security and resolve a loopback token.
	pub fn resolve_token(&mut self) -> anyhow::Result<String> {
		anyhow::ensure!(
			self.tls_cert.is_some() == self.tls_key.is_some(),
			"--tls-cert and --tls-key must be provided together"
		);
		if !self.loopback() {
			anyhow::ensure!(
				self.api_token.is_some(),
				"--api-token is required for a non-loopback --listen address"
			);
			anyhow::ensure!(
				(self.tls_cert.is_some() && self.tls_key.is_some()) || self.allow_insecure_http,
				"a non-loopback listener requires --tls-cert and --tls-key, or explicit --allow-insecure-http"
			);
		}
		let token = self
			.api_token
			.clone()
			.unwrap_or_else(|| format!("{:032x}", rand::random::<u128>()));
		// RFC 9110 tchar, so the same credential works as a WebSocket subprotocol.
		anyhow::ensure!(
			(1..=256).contains(&token.len())
				&& token
					.bytes()
					.all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)),
			"--api-token must contain 1 to 256 ASCII token characters (RFC 9110 tchar)"
		);
		self.api_token = Some(token.clone());
		Ok(token)
	}
}

#[derive(Clone)]
struct ServerState {
	engine: Engine,
	config: Arc<ApiConfig>,
	ws_clients: Arc<Semaphore>,
	preview: watch::Receiver<Option<PreviewDescriptor>>,
}

#[derive(Clone, Debug)]
struct PreviewDescriptor {
	url: String,
	broadcast: Option<String>,
	token: String,
}

/// Build the API and optional static web router.
pub fn router(engine: Engine, config: ApiConfig) -> anyhow::Result<Router> {
	let preview = static_preview(&config);
	let (_, preview) = watch::channel(preview);
	router_with_preview(engine, config, preview)
}

fn router_with_preview(
	engine: Engine,
	config: ApiConfig,
	preview: watch::Receiver<Option<PreviewDescriptor>>,
) -> anyhow::Result<Router> {
	let state = ServerState {
		engine,
		config: Arc::new(config),
		ws_clients: Arc::new(Semaphore::new(MAX_WS_CLIENTS)),
		preview,
	};
	let protected = Router::new()
		.route("/state", get(state_handler))
		.route("/ws", get(ws_handler))
		.route("/preview", get(preview_handler))
		.route("/preview/frame", get(preview_frame_handler))
		.route("/scenes", post(create_scene))
		.route("/scenes/{id}", patch(update_scene).delete(delete_scene))
		.route("/scenes/{id}/duplicate", post(duplicate_scene))
		.route("/scenes/{id}/take", post(take_scene))
		.route("/scenes/{id}/cut", post(cut_scene))
		.route("/scenes/{id}/off-air", post(off_air_scene))
		.route("/scenes/{id}/items", post(add_scene_item))
		.route("/scenes/{id}/frame", get(scene_frame))
		.route("/items/{id}", patch(update_item).delete(delete_item))
		.route("/top/items", post(add_top_item))
		.route("/sources/{id}/play", post(play_source))
		.route("/sources/{id}/stop", post(stop_source))
		.route("/sources/{id}/frame", get(source_frame))
		.route("/sources/{name}", put(put_source).delete(delete_source))
		.route("/audio/{source}", patch(update_audio))
		.route("/show", patch(update_show))
		.route("/undo", post(undo))
		.route("/redo", post(redo))
		.route("/panic", post(panic))
		.route("/live/start", post(start_live))
		.route("/live/stop", post(stop_live))
		.merge(guests::routes())
		.merge(outputs::router())
		.layer(middleware::from_fn_with_state(state.clone(), authenticate))
		.layer(DefaultBodyLimit::max(MAX_BODY_BYTES));

	let mut app = Router::new()
		.route("/api/v1/health", get(health_handler))
		.nest("/api/v1", protected);
	if state.config.web_dir.is_some() {
		app = app
			.route("/", get(web_index))
			.route("/join", get(web_join))
			.route("/join/", get(web_join))
			// A missing API endpoint is still a 404 when we serve the producer.
			.route("/api/v1/{*path}", any(|| async { StatusCode::NOT_FOUND }))
			.route("/{*path}", get(web_asset));
	}
	let app = if let Some(origin) = &state.config.cors_origin {
		let origin = origin.parse::<HeaderValue>().context("invalid --cors-origin")?;
		app.layer(
			CorsLayer::new()
				.allow_origin(origin)
				.allow_methods([
					axum::http::Method::GET,
					axum::http::Method::POST,
					axum::http::Method::PATCH,
					axum::http::Method::PUT,
					axum::http::Method::DELETE,
				])
				.allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]),
		)
	} else {
		app
	};
	Ok(app.with_state(state))
}

/// Serve the configured router. TLS is used whenever both certificate paths
/// are supplied. A plain HTTP listener is allowed only by explicit policy.
pub async fn serve(engine: Engine, mut config: ApiConfig) -> anyhow::Result<()> {
	let token = config.resolve_token()?;
	let addr = config.listen;
	let cert = config.tls_cert.clone();
	let key = config.tls_key.clone();
	let initial_preview = config
		.preview_relay
		.is_none()
		.then(|| static_preview(&config))
		.flatten();
	let (preview_tx, preview_rx) = watch::channel(initial_preview);
	let preview_task = config.preview_relay.clone().map(|relay| {
		let program = engine.program();
		let token = config.preview_token.clone();
		let broadcast = config.preview_broadcast.clone();
		tokio::spawn(async move {
			publish_preview(program, relay, token, broadcast, preview_tx).await;
		})
	});
	let app = router_with_preview(engine.clone(), config, preview_rx)?;
	// Bound before the URL is printed, which names the port the OS picked.
	let listener = std::net::TcpListener::bind(addr).context("cannot bind API listener")?;
	listener.set_nonblocking(true)?;
	let addr = listener.local_addr()?;
	tracing::info!(listen = %addr, "moq-studio control API ready");
	if addr.ip().is_loopback() {
		let scheme = if cert.is_some() && key.is_some() {
			"https"
		} else {
			"http"
		};
		let fragment = url::form_urlencoded::Serializer::new(String::new())
			.append_pair("token", &token)
			.finish();
		let url = format!("{scheme}://{addr}/#{fragment}");
		println!("moq-studio control API ready at {url}");
	}
	let result = if let (Some(cert), Some(key)) = (cert, key) {
		let tls = match axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await {
			Ok(tls) => tls,
			Err(error) => {
				if let Some(task) = &preview_task {
					task.abort();
				}
				return Err(error).context("cannot load API TLS certificate and key");
			}
		};
		let handle = axum_server::Handle::new();
		let server = axum_server::from_tcp_rustls(listener, tls)?
			.handle(handle.clone())
			.serve(app.into_make_service());
		tokio::pin!(server);
		tokio::select! {
			result = &mut server => result.context("API TLS server failed"),
			_ = shutdown_signal(engine.clone()) => {
				handle.graceful_shutdown(Some(Duration::from_secs(5)));
				server.await.context("API TLS server failed")
			}
		}
	} else {
		let listener = tokio::net::TcpListener::from_std(listener)?;
		axum::serve(listener, app)
			.with_graceful_shutdown(shutdown_signal(engine.clone()))
			.await
			.context("API server failed")
	};
	if let Some(task) = preview_task {
		task.abort();
	}
	result
}

fn static_preview(config: &ApiConfig) -> Option<PreviewDescriptor> {
	if config.preview_relay.is_some() {
		return None;
	}
	let token = config.preview_token.as_deref().filter(|token| !token.is_empty())?;
	let source_url = url::Url::parse(config.preview_url.as_deref()?).ok()?;
	if !preview_token_is_distinct(&source_url, token) {
		return None;
	}
	Some(PreviewDescriptor {
		url: redact_preview_url(source_url.as_str())?,
		broadcast: config.preview_broadcast.as_deref().map(redact_text),
		token: token.to_owned(),
	})
}

/// Publish `program` privately to `relay` for as long as the engine runs, advertising it in
/// `published` only while a session proved it private.
async fn publish_preview(
	program: moq_net::origin::Consumer,
	relay: Relay,
	token: Option<String>,
	broadcast: Option<String>,
	published: watch::Sender<Option<PreviewDescriptor>>,
) {
	let Some(token) = token.filter(|value| !value.is_empty()) else {
		tracing::warn!("private preview relay requires --preview-token");
		return;
	};
	if !preview_token_is_distinct(&relay.url, &token) {
		tracing::warn!("private preview token must be distinct from the relay publish credential");
		return;
	}
	let mut retry = Retry::default();
	loop {
		let started = kio::clock::now();
		let Err(error) = preview_session(&program, &relay, &token, broadcast.as_deref(), &published).await;
		let error = redact_text(&format!("{error:#}"));
		tracing::warn!(%error, "private preview is unavailable, serving JPEG frames");
		retry.wait(started).await;
	}
}

/// Run one private preview session, returning why it could not start or ended.
///
/// Neither connection reconnects on its own, so a publisher never announces again before the
/// next session has checked the relay from the start.
async fn preview_session(
	program: &moq_net::origin::Consumer,
	relay: &Relay,
	token: &str,
	broadcast: Option<&str>,
	published: &watch::Sender<Option<PreviewDescriptor>>,
) -> anyhow::Result<Infallible> {
	let client = relay.client.clone().with_reconnect(false);
	refuse_open_reads(&client, &relay.url).await?;

	// Verify the read grant on a connection with no publisher first. The hidden
	// route is not announced until the dedicated token has been accepted.
	let verifier = client
		.connect(relay.url.clone())
		.await
		.context("cannot reach the preview relay")?;
	let credential = verifier
		.auth()
		.add(token.to_owned())
		.context("cannot present the preview token")?;
	credential.answered().await.context("the preview token was refused")?;
	let mut grant = credential.grant();
	anyhow::ensure!(
		grant.read().is_some_and(|grant| private_preview_grant(&grant)),
		"the preview token did not receive an isolated read grant"
	);

	let mut url = relay.url.clone();
	url.set_path(&format!("{}/{PREVIEW_PATH}", url.path().trim_end_matches('/')));
	let descriptor = PreviewDescriptor {
		url: redact_preview_url(url.as_str()).context("invalid preview relay URL")?,
		broadcast: broadcast.map(redact_text),
		token: token.to_owned(),
	};
	let publisher = client
		.with_publisher(program.clone())
		.connect(relay.url.clone())
		.await
		.context("cannot publish to the preview relay")?;

	let _advertised = Advertised::new(published, descriptor);
	tokio::select! {
		result = verifier.closed() => {
			result.context("the preview verifier disconnected")?;
			anyhow::bail!("the preview relay closed the verifier")
		}
		result = publisher.closed() => {
			result.context("the preview publisher disconnected")?;
			anyhow::bail!("the preview relay closed the publisher")
		}
		// Any change is checked from the start, on a new session.
		_ = grant.changed() => anyhow::bail!("the preview token's grant changed"),
	}
}

/// A preview descriptor clients may fetch until this drops.
struct Advertised<'a>(&'a watch::Sender<Option<PreviewDescriptor>>);

impl<'a> Advertised<'a> {
	fn new(published: &'a watch::Sender<Option<PreviewDescriptor>>, descriptor: PreviewDescriptor) -> Self {
		published.send_replace(Some(descriptor));
		Self(published)
	}
}

impl Drop for Advertised<'_> {
	fn drop(&mut self) {
		self.0.send_replace(None);
	}
}

/// Prove that a session with no credentials cannot read the preview at `url`.
///
/// Only the relay refusing the session, or a grant that leaves the preview out, proves it. An
/// unreachable relay or one that never reports a grant proves nothing, so it is an error too.
async fn refuse_open_reads(client: &moq_tokio::Client, url: &url::Url) -> anyhow::Result<()> {
	let connection = match client.connect(crate::relay_target(url)).await {
		Ok(connection) => connection,
		Err(error) if error.is_auth() => return Ok(()),
		Err(error) => return Err(error).context("cannot tell whether the preview relay permits unauthenticated reads"),
	};
	let grant = connection
		.auth()
		.grant()
		.peek()
		.context("the preview relay does not report what an unauthenticated session may read")?;
	// Grants are relative to the dialed path, as the publication is.
	anyhow::ensure!(
		!grant.subscribe.matches(PREVIEW_PATH),
		"the preview relay permits unauthenticated reads"
	);
	Ok(())
}

fn preview_token_is_distinct(url: &url::Url, preview_token: &str) -> bool {
	if url.username() == preview_token || url.password() == Some(preview_token) {
		return false;
	}
	!url.query_pairs().any(|(key, value)| {
		matches!(
			key.as_ref(),
			"token" | "jwt" | "key" | "secret" | "publish_token" | "preview_token"
		) && value == preview_token
	})
}

fn private_preview_grant(grant: &moq_net::auth::Grant) -> bool {
	grant.publish.is_empty()
		&& grant.subscribe == moq_net::Prefixes::all()
		&& grant.dial.is_empty()
		&& grant.accept.is_empty()
		&& grant.push.is_empty()
		&& grant.listen.is_empty()
}

async fn shutdown_signal(engine: Engine) {
	let mut stopped = engine.stopped_changes();
	#[cfg(unix)]
	{
		let Ok(mut terminate) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) else {
			let _ = tokio::signal::ctrl_c().await;
			return;
		};
		tokio::select! {
			_ = tokio::signal::ctrl_c() => {},
			_ = terminate.recv() => {},
			_ = stopped.changed() => {},
		}
	}
	#[cfg(not(unix))]
	{
		tokio::select! {
			_ = tokio::signal::ctrl_c() => {},
			_ = stopped.changed() => {},
		}
	}
}

async fn authenticate(State(state): State<ServerState>, request: Request<Body>, next: Next) -> Response {
	let path = request.uri().path();
	let supplied = bearer_token(request.headers()).or_else(|| {
		(path == "/ws")
			.then(|| websocket_protocol(request.headers()))
			.flatten()
			.map(|(_, token)| token)
	});
	let matches =
		|expected: &str| supplied.is_some_and(|value| bool::from(expected.as_bytes().ct_eq(value.as_bytes())));
	let valid_api = state.config.api_token.as_deref().is_some_and(matches);
	let valid_preview = (path == "/preview" || path.starts_with("/preview/"))
		&& state.config.preview_token.as_deref().is_some_and(matches);
	if valid_api || valid_preview {
		let mut request = request;
		request.extensions_mut().insert(if valid_preview && !valid_api {
			Credential::Preview
		} else {
			Credential::Api
		});
		return next.run(request).await;
	}
	([(header::WWW_AUTHENTICATE, "Bearer")], ApiError::unauthorized()).into_response()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Credential {
	Api,
	Preview,
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
	let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
	let (scheme, token) = value.split_once(' ')?;
	if !scheme.eq_ignore_ascii_case("bearer") {
		return None;
	}
	let token = token.trim();
	(!token.is_empty() && !token.chars().any(char::is_whitespace)).then_some(token)
}

fn websocket_protocol(headers: &HeaderMap) -> Option<(&str, &str)> {
	let value = headers.get(header::SEC_WEBSOCKET_PROTOCOL)?.to_str().ok()?;
	let (scheme, token) = value.split_once(',')?;
	let (scheme, token) = (scheme.trim(), token.trim());
	(scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.contains(',')).then_some((scheme, token))
}

async fn health_handler() -> Json<serde_json::Value> {
	Json(serde_json::json!({"ok": true, "service": "moq-studio", "version": 1}))
}

async fn state_handler(State(state): State<ServerState>) -> Json<ApiState> {
	Json(ApiState::from_snapshot(&state.engine.snapshot()))
}

async fn ws_handler(State(state): State<ServerState>, upgrade: WebSocketUpgrade, headers: HeaderMap) -> Response {
	let permit = match state.ws_clients.clone().try_acquire_owned() {
		Ok(permit) => permit,
		Err(_) => return ApiError::unavailable().into_response(),
	};
	let upgrade = if let Some((scheme, _)) = websocket_protocol(&headers) {
		upgrade.protocols([scheme.to_owned()])
	} else {
		upgrade
	};
	let upgrade = upgrade.max_message_size(MAX_BODY_BYTES).max_frame_size(MAX_BODY_BYTES);
	upgrade
		.on_upgrade(move |mut socket| async move {
			let _permit = permit;
			let mut show = state.engine.subscribe_show();
			let mut telemetry = state.engine.subscribe();
			let mut revision = None;
			loop {
				// A tick for a newer revision must wait for its complete state.
				let full = if revision.is_none() {
					true
				} else {
					tokio::select! {
						change = show.changed() => {
							if change.is_err() { break }
							true
						}
						change = telemetry.changed() => {
							if change.is_err() { break }
							false
						}
						message = socket.recv() => match message {
							Some(Ok(axum::extract::ws::Message::Text(text))) => {
								let ack = ws_dispatch(&state, text.as_bytes()).await;
								let Ok(text) = serde_json::to_string(&ack) else { break };
								if socket.send(axum::extract::ws::Message::Text(text.into())).await.is_err() {
									break;
								}
								continue;
							}
							Some(Ok(axum::extract::ws::Message::Close(_))) | None | Some(Err(_)) => break,
							Some(Ok(_)) => continue,
						},
					}
				};
				if full {
					show.mark_unchanged();
				}
				let sample = telemetry.borrow_and_update().clone();
				let current = Some(sample.show.revision);
				let text = if full {
					if revision == current {
						continue;
					}
					revision = current;
					serde_json::to_string(&WsState {
						kind: "state",
						state: ApiState::from_snapshot(&sample),
					})
				} else {
					if revision != current {
						continue;
					}
					serde_json::to_string(&WsTick::new(&sample))
				};
				let Ok(text) = text else { break };
				if socket
					.send(axum::extract::ws::Message::Text(text.into()))
					.await
					.is_err()
				{
					break;
				}
			}
		})
		.into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsCommandFrame {
	#[serde(rename = "type")]
	kind: String,
	id: String,
	op: String,
	#[serde(default)]
	params: serde_json::Value,
}

#[derive(Debug, Serialize)]
struct WsAck {
	#[serde(rename = "type")]
	kind: &'static str,
	id: String,
	ok: bool,
	#[serde(skip_serializing_if = "Option::is_none")]
	revision: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	result: Option<serde_json::Value>,
	#[serde(skip_serializing_if = "Option::is_none")]
	error: Option<ApiErrorBody>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsItemCommand {
	#[serde(alias = "item_id")]
	id: u64,
	patch: ItemPatch,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsAudioCommand {
	#[serde(alias = "name", alias = "source")]
	id: String,
	patch: AudioPatch,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsSceneCommand {
	#[serde(alias = "scene_id")]
	id: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsDuplicateCommand {
	#[serde(alias = "scene_id")]
	id: u64,
	#[serde(default)]
	name: Option<String>,
	#[serde(default)]
	index: Option<usize>,
	#[serde(default)]
	gesture: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsCutCommand {
	#[serde(default)]
	#[serde(alias = "scene", alias = "scene_id")]
	id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsScenePatchCommand {
	#[serde(alias = "scene_id")]
	id: u64,
	patch: ScenePatch,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsSourceCommand {
	name: String,
	source: Source,
	#[serde(default)]
	gesture: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsSourceNameCommand {
	name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsLiveCommand {
	on: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsAddItemCommand {
	#[serde(default)]
	#[serde(alias = "scene_id")]
	scene: Option<u64>,
	#[serde(default)]
	top: bool,
	item: ItemInput,
}

fn ws_condition(params: &serde_json::Value) -> Result<Condition, ApiError> {
	let expected_revision = params
		.get("expected_revision")
		.map(|value| serde_json::from_value(value.clone()).map_err(ApiError::bad_request))
		.transpose()?;
	Ok(Condition {
		expected_revision,
		gesture: None,
	})
}

async fn ws_dispatch(state: &ServerState, bytes: &[u8]) -> WsAck {
	let frame = match serde_json::from_slice::<WsCommandFrame>(bytes) {
		Ok(frame) if frame.kind == "cmd" => frame,
		_ => {
			return WsAck {
				kind: "ack",
				id: String::new(),
				ok: false,
				revision: None,
				result: None,
				error: Some(ApiError::bad_request("invalid WebSocket command").body),
			};
		}
	};
	let id = if frame.id.len() <= 128 && !frame.id.chars().any(char::is_control) {
		frame.id
	} else {
		String::new()
	};
	let result = ws_command(state, &frame.op, frame.params).await;
	match result {
		Ok((snapshot, result)) => WsAck {
			kind: "ack",
			id,
			ok: true,
			revision: Some(snapshot.show.revision),
			result,
			error: None,
		},
		Err(error) => WsAck {
			kind: "ack",
			id,
			ok: false,
			revision: None,
			result: None,
			error: Some(error.body),
		},
	}
}

async fn ws_command(
	state: &ServerState,
	op: &str,
	params: serde_json::Value,
) -> Result<(Arc<TelemetrySnapshot>, Option<serde_json::Value>), ApiError> {
	let condition = ws_condition(&params)?;
	let mut params = params;
	if let serde_json::Value::Object(fields) = &mut params {
		fields.remove("expected_revision");
	}
	let mut command_result = None;
	let snapshot = match op {
		"patch_item" => {
			let input: WsItemCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(
				state.clone(),
				condition,
				Mutation::PatchItem(item_id(&input.id.to_string())?, input.patch),
			)
			.await?
		}
		"patch_audio" => {
			let input: WsAudioCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(state.clone(), condition, Mutation::PatchAudio(input.id, input.patch)).await?
		}
		"create_scene" => {
			dispatch_edit(
				state.clone(),
				condition,
				Mutation::CreateScene(serde_json::from_value(params).map_err(ApiError::bad_request)?),
			)
			.await?
		}
		"duplicate_scene" => {
			let input: WsDuplicateCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(
				state.clone(),
				condition,
				Mutation::DuplicateScene {
					id: SceneId::from_u64(input.id),
					name: input.name,
					index: input.index,
					gesture: input.gesture,
				},
			)
			.await?
		}
		"patch_scene" => {
			let input: WsScenePatchCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(
				state.clone(),
				condition,
				Mutation::PatchScene(scene_id(&input.id.to_string())?, input.patch),
			)
			.await?
		}
		"delete_scene" => {
			let input: WsSceneCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(
				state.clone(),
				condition,
				Mutation::DeleteScene(scene_id(&input.id.to_string())?),
			)
			.await?
		}
		"add_item" => {
			let input: WsAddItemCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			let layer = if input.top {
				LayerId::Top
			} else {
				LayerId::Scene(SceneId::from_u64(
					input.scene.ok_or_else(|| ApiError::bad_request("scene is required"))?,
				))
			};
			let gesture = input.item.gesture;
			let index = input.item.index;
			let item = item_from_input(input.item);
			let item_id = item.id().as_u64();
			let snapshot =
				dispatch_edit(state.clone(), condition, Mutation::AddItem(layer, item, index, gesture)).await?;
			command_result = Some(serde_json::json!({"item_id": item_id}));
			snapshot
		}
		"delete_item" => {
			let input: WsSceneCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(
				state.clone(),
				condition,
				Mutation::DeleteItem(item_id(&input.id.to_string())?),
			)
			.await?
		}
		"put_source" => {
			let input: WsSourceCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(
				state.clone(),
				Condition {
					gesture: input.gesture,
					..condition
				},
				Mutation::PutSource(input.name, input.source, input.gesture),
			)
			.await?
		}
		"delete_source" => {
			let input: WsSourceNameCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(state.clone(), condition, Mutation::DeleteSource(input.name)).await?
		}
		"patch_show" => {
			dispatch_edit(
				state.clone(),
				condition,
				Mutation::PatchShow(serde_json::from_value(params).map_err(ApiError::bad_request)?),
			)
			.await?
		}
		"take" => {
			let input: WsSceneCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			state
				.engine
				.take(scene_id(&input.id.to_string())?)
				.await
				.map_err(ApiError::command)?
		}
		"cut" => {
			let input: WsCutCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			state
				.engine
				.cut(input.id.map(SceneId::from_u64))
				.await
				.map_err(ApiError::command)?
		}
		"off_air" => {
			let input: WsSceneCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			command_snapshot(
				state
					.engine
					.dispatch(Command::SetOffAir(Some(scene_id(&input.id.to_string())?)))
					.await
					.map_err(ApiError::command)?,
			)?
		}
		"undo" => state.engine.undo().await.map_err(ApiError::command)?.1,
		"redo" => state.engine.redo().await.map_err(ApiError::command)?.1,
		"panic" => state.engine.panic().await.map_err(ApiError::command)?,
		"play" => {
			let input: WsSourceNameCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			command_snapshot(
				state
					.engine
					.dispatch(Command::Play(input.name))
					.await
					.map_err(ApiError::command)?,
			)?
		}
		"stop" => {
			let input: WsSourceNameCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			command_snapshot(
				state
					.engine
					.dispatch(Command::Stop(input.name))
					.await
					.map_err(ApiError::command)?,
			)?
		}
		"go_live" => {
			let input: WsLiveCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			command_snapshot(
				state
					.engine
					.dispatch(if input.on { Command::GoLive } else { Command::EndStream })
					.await
					.map_err(ApiError::command)?,
			)?
		}
		_ => return Err(ApiError::bad_request("unknown WebSocket command")),
	};
	Ok((snapshot, command_result))
}

#[derive(Debug, Serialize)]
struct WsState {
	#[serde(rename = "type")]
	kind: &'static str,
	#[serde(flatten)]
	state: ApiState,
}

#[derive(Debug, Serialize)]
struct WsTick {
	#[serde(rename = "type")]
	kind: &'static str,
	revision: u64,
	sources: BTreeMap<String, ApiSourceState>,
	peak_audio_levels: BTreeMap<String, f32>,
	health: ApiHealth,
	live: &'static str,
}

impl WsTick {
	fn new(sample: &TelemetrySnapshot) -> Self {
		Self {
			kind: "tick",
			revision: sample.show.revision,
			sources: sample
				.show
				.collection
				.sources()
				.iter()
				.map(|(name, source)| (name.clone(), ApiSourceState::new(source, sample.sources.get(name))))
				.collect(),
			peak_audio_levels: sample.peak_audio_levels.clone(),
			live: live_name(sample.live),
			health: ApiHealth::from_snapshot(&sample.health),
		}
	}
}

async fn preview_handler(State(state): State<ServerState>, Extension(credential): Extension<Credential>) -> Response {
	let descriptor = state.preview.borrow().clone();
	preview_response(descriptor, credential, &state.config)
}

fn preview_response(descriptor: Option<PreviewDescriptor>, credential: Credential, config: &ApiConfig) -> Response {
	// A producer that authenticated with the API bearer may receive the
	// read-only preview descriptor. A preview bearer is also allowed to read
	// it, while all other routes remain API-bearer-only.
	if let Some(descriptor) = descriptor.filter(|_| private_preview_allowed(credential, config)) {
		no_store_json(PreviewResponse {
			mode: "moq",
			url: descriptor.url,
			broadcast: descriptor.broadcast,
			token: Some(descriptor.token),
		})
	} else {
		no_store_json(PreviewResponse {
			mode: "frame",
			url: "/api/v1/preview/frame".to_owned(),
			broadcast: None,
			token: None,
		})
	}
}

fn private_preview_allowed(credential: Credential, config: &ApiConfig) -> bool {
	matches!(credential, Credential::Api | Credential::Preview) && config.preview_token.is_some()
}

fn no_store_json(value: PreviewResponse) -> Response {
	let mut response = Json(value).into_response();
	response
		.headers_mut()
		.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	response
}

fn redact_preview_url(value: &str) -> Option<String> {
	let mut url = url::Url::parse(value).ok()?;
	if !url.username().is_empty() || url.password().is_some() {
		let _ = url.set_username("");
		let _ = url.set_password(None);
	}
	let pairs: Vec<_> = url
		.query_pairs()
		.filter(|(key, _)| {
			!matches!(
				key.as_ref(),
				"token" | "key" | "secret" | "jwt" | "sig" | "password" | "publish_token" | "preview_token"
			)
		})
		.map(|(key, value)| (key.into_owned(), value.into_owned()))
		.collect();
	let query = (!pairs.is_empty()).then(|| {
		url::form_urlencoded::Serializer::new(String::new())
			.extend_pairs(pairs)
			.finish()
	});
	url.set_query(query.as_deref());
	Some(url.to_string())
}

async fn preview_frame_handler(State(state): State<ServerState>) -> Result<Response, ApiError> {
	let (_, jpeg) = state.engine.preview_frame().await.map_err(ApiError::bad_request)?;
	Ok(jpeg_response(jpeg))
}

async fn scene_frame(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Response, ApiError> {
	let scene = scene_id(&id)?;
	if state.engine.snapshot().show.collection.scene_by_id(scene).is_none() {
		return Err(ApiError::not_found("scene not found"));
	}
	thumbnail(&state, Thumbnail::Scene(scene)).await
}

async fn source_frame(State(state): State<ServerState>, Path(name): Path<String>) -> Result<Response, ApiError> {
	if !state.engine.snapshot().show.collection.sources().contains_key(&name) {
		return Err(ApiError::not_found("source not found"));
	}
	thumbnail(&state, Thumbnail::Source(name)).await
}

/// A small JPEG, or 204 while there is no picture yet.
async fn thumbnail(state: &ServerState, thumbnail: Thumbnail) -> Result<Response, ApiError> {
	let jpeg = state.engine.thumbnail(thumbnail).await.map_err(ApiError::bad_request)?;
	Ok(jpeg.map_or_else(|| StatusCode::NO_CONTENT.into_response(), jpeg_response))
}

fn jpeg_response(jpeg: bytes::Bytes) -> Response {
	let mut response = Response::new(Body::from(jpeg));
	response
		.headers_mut()
		.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
	response
		.headers_mut()
		.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	response
}

#[derive(Debug, Serialize)]
pub struct PreviewResponse {
	pub mode: &'static str,
	pub url: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub broadcast: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ApiState {
	pub version: u32,
	pub revision: u64,
	pub collection: ApiCollection,
	pub program_scene: Option<u64>,
	pub off_air_scene: Option<u64>,
	pub undo: Option<String>,
	pub redo: Option<String>,
	pub sources: BTreeMap<String, ApiSourceState>,
	pub guests: crate::guests::Roster,
	pub peak_audio_levels: BTreeMap<String, f32>,
	pub live: &'static str,
	pub health: ApiHealth,
	pub destinations: Vec<crate::engine::DestinationStatus>,
	pub recording: Option<crate::record::Status>,
	pub video_pts: Option<u64>,
	pub audio_pts: Option<u64>,
}

impl ApiState {
	pub fn from_snapshot(snapshot: &TelemetrySnapshot) -> Self {
		let show = &snapshot.show;
		let tick = WsTick::new(snapshot);
		let mut collection = ApiCollection::from_collection(&show.collection);
		// Producers display effective routing, including automatic Take/Cut.
		for (name, runtime) in &snapshot.sources {
			if runtime.heard {
				collection.audio.entry(name.clone()).or_default().set_heard(true);
			}
		}
		Self {
			version: 1,
			revision: show.revision,
			collection,
			program_scene: show.program_scene.map(SceneId::as_u64),
			off_air_scene: show.off_air_scene.map(SceneId::as_u64),
			undo: show.undo.clone(),
			redo: show.redo.clone(),
			sources: tick.sources,
			guests: show.guests.clone(),
			peak_audio_levels: tick.peak_audio_levels,
			live: tick.live,
			health: tick.health,
			destinations: show.destinations.clone(),
			recording: show.recording.clone(),
			video_pts: snapshot.video_pts.map(|pts| pts.value()),
			audio_pts: snapshot.audio_pts.map(|pts| pts.value()),
		}
	}
}

#[derive(Debug, Serialize)]
pub struct ApiCollection {
	pub canvas: Canvas,
	pub transition: Transition,
	pub scenes: Vec<ApiScene>,
	pub top: Vec<ApiItem>,
	pub sources: BTreeMap<String, Source>,
	pub audio: BTreeMap<String, Audio>,
}

impl ApiCollection {
	fn from_collection(collection: &Collection) -> Self {
		Self {
			canvas: collection.canvas(),
			transition: collection.transition().clone(),
			scenes: collection.scenes().iter().map(ApiScene::from_scene).collect(),
			top: collection.top().iter().map(ApiItem::from_item).collect(),
			sources: collection.sources().clone(),
			audio: collection.audio().clone(),
		}
	}
}

#[derive(Debug, Serialize)]
pub struct ApiScene {
	pub id: u64,
	pub name: String,
	pub items: Vec<ApiItem>,
}

impl ApiScene {
	fn from_scene(scene: &Scene) -> Self {
		Self {
			id: scene.id().as_u64(),
			name: scene.name.clone(),
			items: scene.items.iter().map(ApiItem::from_item).collect(),
		}
	}
}

#[derive(Debug, Serialize)]
pub struct ApiItem {
	pub id: u64,
	pub source: String,
	pub rect: Rect,
	pub visible: bool,
	pub locked: bool,
	pub shape: Shape,
	pub crop: Crop,
	pub filters: Vec<Filter>,
}

impl ApiItem {
	fn from_item(item: &Item) -> Self {
		Self {
			id: item.id().as_u64(),
			source: item.source.clone(),
			rect: item.rect,
			visible: item.visible,
			locked: item.locked,
			shape: item.shape,
			crop: item.crop,
			filters: item.filters.clone(),
		}
	}
}

#[derive(Debug, Serialize)]
pub struct ApiSourceState {
	pub kind: &'static str,
	pub status: &'static str,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub error: Option<String>,
	pub heard: bool,
	pub muted: bool,
	pub peak: f32,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub playback: Option<ApiPlayback>,
	/// The picture's size in pixels, once known.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub width: Option<u32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub height: Option<u32>,
}

impl ApiSourceState {
	fn new(source: &Source, runtime: Option<&SourceSnapshot>) -> Self {
		let (status, error) = runtime
			.map(|value| status_name(&value.status))
			.unwrap_or(("offline", None));
		let size = runtime.and_then(|value| value.size);
		Self {
			kind: source_kind(source),
			status,
			error,
			heard: runtime.is_some_and(|value| value.heard),
			muted: runtime.is_some_and(|value| value.muted),
			peak: runtime.map_or(0.0, |value| value.peak),
			playback: runtime.and_then(|value| value.playback.as_ref().map(ApiPlayback::from_playback)),
			width: size.map(|(width, _)| width),
			height: size.map(|(_, height)| height),
		}
	}
}

#[derive(Debug, Serialize)]
pub struct ApiPlayback {
	pub play: u64,
	/// Milliseconds elapsed since the media run began, measured on the mixer
	/// clock. This is useful to clients without exposing a process-local
	/// monotonic instant or an unstable debug representation.
	pub begun_ms_ago: Option<u64>,
	/// Milliseconds elapsed since the media run ended.
	pub ended_ms_ago: Option<u64>,
	pub stopped: bool,
}
impl ApiPlayback {
	fn from_playback(playback: &PlaybackState) -> Self {
		Self {
			play: playback.play,
			begun_ms_ago: playback.begun.map(|time| time.elapsed().as_millis() as u64),
			ended_ms_ago: playback.ended.map(|time| time.elapsed().as_millis() as u64),
			stopped: playback.stopped,
		}
	}
}

#[derive(Debug, Serialize)]
pub struct ApiHealth {
	pub frame_time_us: Option<u64>,
	pub gpu_copies: u64,
	pub encoder_load: u64,
	pub render_error: Option<String>,
}
impl ApiHealth {
	fn from_snapshot(health: &HealthSnapshot) -> Self {
		Self {
			frame_time_us: health.frame_time.map(|duration| duration.as_micros() as u64),
			gpu_copies: health.gpu_copies,
			encoder_load: health.encoder_load,
			render_error: health.render_error.as_deref().map(redact_text),
		}
	}
}

fn live_name(live: LiveState) -> &'static str {
	match live {
		LiveState::Off => "off",
		LiveState::Starting => "starting",
		LiveState::Live => "live",
		LiveState::Ending => "ending",
	}
}
fn source_kind(source: &Source) -> &'static str {
	match source {
		Source::Image { .. } => "image",
		Source::Media { .. } => "media",
		Source::Color { .. } => "color",
		Source::Broadcast { .. } => "broadcast",
		Source::Text(_) => "text",
		Source::Scene { .. } => "scene",
	}
}
fn status_name(status: &moq_scene::source::Status) -> (&'static str, Option<String>) {
	match status {
		moq_scene::source::Status::Starting => ("starting", None),
		moq_scene::source::Status::Live => ("live", None),
		moq_scene::source::Status::Offline => ("offline", None),
		moq_scene::source::Status::Failed(error) => ("failed", Some(redact_text(error))),
		moq_scene::source::Status::Ended => ("ended", None),
		_ => ("unknown", None),
	}
}

pub(crate) fn redact_text(value: &str) -> String {
	let mut output = value.to_owned();
	for marker in [
		"token=",
		"jwt=",
		"secret=",
		"key=",
		"sig=",
		"password=",
		"publish_token=",
		"preview_token=",
	] {
		while let Some(start) = output.find(marker) {
			let value_start = start + marker.len();
			let value_end = output[value_start..]
				.find(|character: char| character.is_ascii_whitespace() || matches!(character, '&' | '"' | '\''))
				.map_or(output.len(), |offset| value_start + offset);
			output.replace_range(start..value_end, "[redacted]");
		}
	}
	while let Some(start) = output.find("Bearer ") {
		let value_start = start + "Bearer ".len();
		let value_end = output[value_start..]
			.find(char::is_whitespace)
			.map_or(output.len(), |offset| value_start + offset);
		output.replace_range(start..value_end, "[redacted]");
	}
	output
}

// Axum returns 422 for a schema mismatch and can quote secrets from the request.
// Use the control API's generic 400 while preserving transport errors such as 413.
struct Input<T>(T);

impl<T: serde::de::DeserializeOwned> FromRequest<ServerState> for Input<T> {
	type Rejection = ApiError;

	async fn from_request(request: Request<Body>, state: &ServerState) -> Result<Self, ApiError> {
		match Json::<T>::from_request(request, state).await {
			Ok(Json(value)) => Ok(Self(value)),
			Err(error) => Err(ApiError {
				status: match error.status() {
					StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
					status => status,
				},
				body: ApiErrorBody {
					code: "invalid_input",
					message: "the control request is invalid",
					field: None,
				},
			}),
		}
	}
}

struct ControlQuery<T>(T);

impl<T> FromRequestParts<ServerState> for ControlQuery<T>
where
	T: serde::de::DeserializeOwned + Send,
{
	type Rejection = ApiError;

	async fn from_request_parts(parts: &mut axum::http::request::Parts, state: &ServerState) -> Result<Self, ApiError> {
		axum::extract::Query::<T>::from_request_parts(parts, state)
			.await
			.map(|axum::extract::Query(value)| Self(value))
			.map_err(|_| ApiError::bad_request("invalid control query"))
	}
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemInput {
	source: String,
	rect: Rect,
	#[serde(default)]
	index: Option<usize>,
	#[serde(default)]
	visible: Option<bool>,
	#[serde(default)]
	locked: Option<bool>,
	#[serde(default)]
	shape: Option<Shape>,
	#[serde(default)]
	crop: Option<Crop>,
	#[serde(default)]
	filters: Option<Vec<Filter>>,
	/// Consecutive source creation and placement edits share one undo entry.
	#[serde(default)]
	gesture: Option<u64>,
}
fn item_from_input(input: ItemInput) -> Item {
	let mut item = Item::new(input.source, input.rect);
	item.visible = input.visible.unwrap_or(true);
	item.locked = input.locked.unwrap_or(false);
	item.shape = input.shape.unwrap_or_default();
	item.crop = input.crop.unwrap_or_default();
	item.filters = input.filters.unwrap_or_default();
	item
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
	#[serde(default)]
	expected_revision: Option<u64>,
	#[serde(default)]
	gesture: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct DuplicateInput {
	#[serde(default)]
	name: Option<String>,
	#[serde(default)]
	index: Option<usize>,
	#[serde(default)]
	gesture: Option<u64>,
}

async fn edit(state: ServerState, condition: Condition, mutation: Mutation) -> Result<Json<ApiState>, ApiError> {
	let snapshot = dispatch_edit(state, condition, mutation).await?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}

async fn dispatch_edit(
	state: ServerState,
	condition: Condition,
	mutation: Mutation,
) -> Result<Arc<TelemetrySnapshot>, ApiError> {
	let result = state
		.engine
		.dispatch(Command::Edit {
			mutation,
			expected_revision: condition.expected_revision,
		})
		.await
		.map_err(ApiError::command)?;
	command_snapshot(result)
}

fn scene_id(id: &str) -> Result<SceneId, ApiError> {
	id.parse().map(SceneId::from_u64).map_err(ApiError::bad_request)
}
fn item_id(id: &str) -> Result<Id, ApiError> {
	id.parse().map(Id::from_u64).map_err(ApiError::bad_request)
}

async fn create_scene(
	State(state): State<ServerState>,
	ControlQuery(condition): ControlQuery<Condition>,
	Input(input): Input<CreateScene>,
) -> Result<Json<ApiState>, ApiError> {
	edit(state, condition, Mutation::CreateScene(input)).await
}
async fn update_scene(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
	Input(patch): Input<ScenePatch>,
) -> Result<Json<ApiState>, ApiError> {
	edit(state, condition, Mutation::PatchScene(scene_id(&id)?, patch)).await
}
async fn duplicate_scene(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
	request: Request<Body>,
) -> Result<Json<ApiState>, ApiError> {
	let id = scene_id(&id)?;
	let bytes = axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES)
		.await
		.map_err(|_| ApiError::bad_request("invalid control request"))?;
	let input = if bytes.is_empty() {
		DuplicateInput::default()
	} else {
		serde_json::from_slice(&bytes).map_err(ApiError::bad_request)?
	};
	edit(
		state,
		condition,
		Mutation::DuplicateScene {
			id,
			name: input.name,
			index: input.index,
			gesture: input.gesture,
		},
	)
	.await
}
async fn delete_scene(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
) -> Result<Json<ApiState>, ApiError> {
	edit(state, condition, Mutation::DeleteScene(scene_id(&id)?)).await
}
async fn take_scene(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let id = scene_id(&id)?;
	let snapshot = state.engine.take(id).await.map_err(ApiError::command)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn cut_scene(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = state
		.engine
		.cut(Some(scene_id(&id)?))
		.await
		.map_err(ApiError::command)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn off_air_scene(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let scene = scene_id(&id)?;
	let result = state
		.engine
		.dispatch(Command::SetOffAir(Some(scene)))
		.await
		.map_err(ApiError::command)?;
	let snapshot = command_snapshot(result)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}

async fn add_scene_item(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
	Input(input): Input<ItemInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
	add_item(state, condition, LayerId::Scene(scene_id(&id)?), input).await
}
async fn add_top_item(
	State(state): State<ServerState>,
	ControlQuery(condition): ControlQuery<Condition>,
	Input(input): Input<ItemInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
	add_item(state, condition, LayerId::Top, input).await
}
async fn add_item(
	state: ServerState,
	condition: Condition,
	layer: LayerId,
	input: ItemInput,
) -> Result<Json<serde_json::Value>, ApiError> {
	let gesture = input.gesture;
	let index = input.index;
	let item = item_from_input(input);
	let item_id = item.id().as_u64();
	let response = edit(state, condition, Mutation::AddItem(layer, item, index, gesture))
		.await?
		.0;
	Ok(Json(serde_json::json!({"item_id": item_id, "state": response})))
}
async fn update_item(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
	Input(patch): Input<ItemPatch>,
) -> Result<Json<ApiState>, ApiError> {
	edit(state, condition, Mutation::PatchItem(item_id(&id)?, patch)).await
}
async fn delete_item(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
) -> Result<Json<ApiState>, ApiError> {
	edit(state, condition, Mutation::DeleteItem(item_id(&id)?)).await
}
async fn put_source(
	State(state): State<ServerState>,
	Path(name): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
	Input(source): Input<Source>,
) -> Result<Json<ApiState>, ApiError> {
	let gesture = condition.gesture;
	edit(state, condition, Mutation::PutSource(name, source, gesture)).await
}
async fn delete_source(
	State(state): State<ServerState>,
	Path(name): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
) -> Result<Json<ApiState>, ApiError> {
	edit(state, condition, Mutation::DeleteSource(name)).await
}
async fn update_audio(
	State(state): State<ServerState>,
	Path(name): Path<String>,
	ControlQuery(condition): ControlQuery<Condition>,
	Input(patch): Input<AudioPatch>,
) -> Result<Json<ApiState>, ApiError> {
	edit(state, condition, Mutation::PatchAudio(name, patch)).await
}
async fn update_show(
	State(state): State<ServerState>,
	ControlQuery(condition): ControlQuery<Condition>,
	Input(patch): Input<ShowPatch>,
) -> Result<Json<ApiState>, ApiError> {
	edit(state, condition, Mutation::PatchShow(patch)).await
}
async fn play_source(State(state): State<ServerState>, Path(name): Path<String>) -> Result<Json<ApiState>, ApiError> {
	source_media(&state, name, true).await
}
async fn stop_source(State(state): State<ServerState>, Path(name): Path<String>) -> Result<Json<ApiState>, ApiError> {
	source_media(&state, name, false).await
}
async fn source_media(state: &ServerState, name: String, play: bool) -> Result<Json<ApiState>, ApiError> {
	let result = state
		.engine
		.dispatch(if play { Command::Play(name) } else { Command::Stop(name) })
		.await
		.map_err(ApiError::command)?;
	let snapshot = command_snapshot(result)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn undo(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let (_, snapshot) = state.engine.undo().await.map_err(ApiError::command)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn redo(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let (_, snapshot) = state.engine.redo().await.map_err(ApiError::command)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn panic(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = state.engine.panic().await.map_err(ApiError::command)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn start_live(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = command_snapshot(
		state
			.engine
			.dispatch(Command::GoLive)
			.await
			.map_err(ApiError::command)?,
	)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn stop_live(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = command_snapshot(
		state
			.engine
			.dispatch(Command::EndStream)
			.await
			.map_err(ApiError::command)?,
	)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
fn command_snapshot(result: crate::engine::CommandResult) -> Result<Arc<TelemetrySnapshot>, ApiError> {
	match result {
		crate::engine::CommandResult::Snapshot(snapshot)
		| crate::engine::CommandResult::Label(_, snapshot)
		| crate::engine::CommandResult::Message(_, snapshot) => Ok(snapshot),
		_ => Err(ApiError::internal("unexpected actor result")),
	}
}
async fn web_index(State(state): State<ServerState>) -> Response {
	web_file(&state, "index.html").await
}
async fn web_join(State(state): State<ServerState>) -> Response {
	web_file(&state, "join/index.html").await
}
async fn web_asset(State(state): State<ServerState>, Path(path): Path<String>) -> Response {
	web_file(&state, &path).await
}
async fn web_file(state: &ServerState, requested: &str) -> Response {
	let Some(root) = &state.config.web_dir else {
		return StatusCode::NOT_FOUND.into_response();
	};
	let path = requested.trim_start_matches('/');
	if path
		.split('/')
		.any(|part| part == ".." || part.is_empty() && !path.is_empty())
		|| path.contains('\\')
	{
		return StatusCode::NOT_FOUND.into_response();
	}
	let root = match tokio::fs::canonicalize(root).await {
		Ok(root) => root,
		Err(_) => return StatusCode::NOT_FOUND.into_response(),
	};
	let file = match tokio::fs::canonicalize(root.join(path)).await {
		Ok(file) => file,
		Err(_) => return StatusCode::NOT_FOUND.into_response(),
	};
	if !file.starts_with(&root)
		|| !tokio::fs::metadata(&file)
			.await
			.is_ok_and(|metadata| metadata.is_file())
	{
		return StatusCode::NOT_FOUND.into_response();
	}
	match tokio::fs::read(file).await {
		Ok(bytes) => {
			let mime = match FsPath::new(path).extension().and_then(|ext| ext.to_str()) {
				Some("html") => "text/html; charset=utf-8",
				Some("js") => "text/javascript",
				Some("css") => "text/css",
				Some("json") => "application/json",
				Some("svg") => "image/svg+xml",
				_ => "application/octet-stream",
			};
			(
				[
					(header::CONTENT_TYPE, mime),
					(header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
				],
				bytes,
			)
				.into_response()
		}
		Err(_) => StatusCode::NOT_FOUND.into_response(),
	}
}

#[derive(Clone, Debug, Serialize)]
struct ApiErrorBody {
	code: &'static str,
	message: &'static str,
	#[serde(skip_serializing_if = "Option::is_none")]
	field: Option<&'static str>,
}

#[derive(Clone, Debug)]
struct ApiError {
	status: StatusCode,
	body: ApiErrorBody,
}
impl ApiError {
	fn unauthorized() -> Self {
		Self {
			status: StatusCode::UNAUTHORIZED,
			body: ApiErrorBody {
				code: "unauthorized",
				message: "authentication is required",
				field: None,
			},
		}
	}
	fn unavailable() -> Self {
		Self {
			status: StatusCode::SERVICE_UNAVAILABLE,
			body: ApiErrorBody {
				code: "unavailable",
				message: "the mixer is at its connection limit",
				field: None,
			},
		}
	}
	fn command(error: anyhow::Error) -> Self {
		match error.downcast_ref::<Rejected>() {
			Some(Rejected::Missing) => Self::not_found("target not found"),
			Some(Rejected::Revision) => Self::conflict(),
			Some(Rejected::DuplicateScene) => Self::conflict_message("a scene with that name already exists"),
			Some(Rejected::HeardMuted) => Self::bad_request_message("muted must be true when heard is cleared"),
			Some(Rejected::InvalidAudio) => Self::bad_request_message("the audio settings are invalid"),
			Some(Rejected::NotMediaSource) => Self::bad_request_message("the source cannot be played"),
			Some(Rejected::RemovedGuest) => {
				Self::bad_request_message("invite the guest again before using this source")
			}
			None => Self::domain(error),
		}
	}
	fn guest(error: anyhow::Error) -> Self {
		if error.to_string().contains("unknown guest") {
			Self::not_found_message("the requested guest was not found")
		} else {
			Self::bad_request_message("the guest request is invalid")
		}
	}
	fn destination(error: anyhow::Error) -> Self {
		let text = error.to_string();
		if text.contains("unknown destination") {
			Self::not_found_message("the requested destination was not found")
		} else if error
			.chain()
			.any(|cause| cause.downcast_ref::<std::io::Error>().is_some())
			|| text.contains("destinations file changed outside the mixer")
			|| text.contains("entity not found")
		{
			Self::internal("destination settings could not be saved")
		} else {
			Self::bad_request_message("the destination settings are invalid")
		}
	}
	fn domain(error: anyhow::Error) -> Self {
		if let Some(error) = error.downcast_ref::<moq_scene::Error>() {
			return match error {
				moq_scene::Error::Conflict(_) => Self::conflict(),
				moq_scene::Error::Invalid(_) => Self::bad_request_message("the scene edit is invalid"),
				_ => Self::internal("scene operation failed"),
			};
		}
		let text = error.to_string();
		if text.contains("end the stream before changing the canvas") {
			return Self::conflict_message("stop the stream before changing the canvas");
		}
		if text.contains("unknown destination") {
			return Self::not_found_message("the requested destination was not found");
		}
		if text.contains("unknown guest") {
			return Self::not_found_message("the requested guest was not found");
		}
		if text.contains("destination") {
			return Self::bad_request_message("the destination settings are invalid");
		}
		Self::internal("control operation failed")
	}
	fn recording(error: anyhow::Error) -> Self {
		if error.to_string().contains("already recording") {
			Self::conflict_message("recording is already active")
		} else {
			Self::internal("recording could not be changed")
		}
	}
	fn bad_request(_: impl std::fmt::Display) -> Self {
		Self::bad_request_message("the control request is invalid")
	}
	fn bad_request_message(message: &'static str) -> Self {
		Self {
			status: StatusCode::BAD_REQUEST,
			body: ApiErrorBody {
				code: "invalid_input",
				message,
				field: None,
			},
		}
	}
	fn not_found(_: &'static str) -> Self {
		Self::not_found_message("the requested control target was not found")
	}
	fn not_found_message(message: &'static str) -> Self {
		Self {
			status: StatusCode::NOT_FOUND,
			body: ApiErrorBody {
				code: "not_found",
				message,
				field: None,
			},
		}
	}
	fn conflict() -> Self {
		Self::conflict_message("the show changed before this request was applied")
	}
	fn conflict_message(message: &'static str) -> Self {
		Self {
			status: StatusCode::CONFLICT,
			body: ApiErrorBody {
				code: "conflict",
				message,
				field: None,
			},
		}
	}
	fn internal(_: &'static str) -> Self {
		Self {
			status: StatusCode::INTERNAL_SERVER_ERROR,
			body: ApiErrorBody {
				code: "internal",
				message: "the mixer could not complete the request",
				field: None,
			},
		}
	}
}
impl IntoResponse for ApiError {
	fn into_response(self) -> Response {
		(self.status, Json(serde_json::json!({"error": self.body}))).into_response()
	}
}

#[cfg(test)]
mod test;
