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
use axum::extract::{DefaultBodyLimit, Extension, Path, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use moq_scene::{
	Audio, Canvas, Collection, Crop, Draft, Filter, Id, Item, Layer, LayerId, Rect, Scene, SceneId, Shape, Source,
	Thumbnail, Transition, Video,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::sync::watch;
use tower_http::cors::CorsLayer;

use crate::engine::{Command, Engine, HealthSnapshot, LiveState, PlaybackState, Relay, SourceSnapshot, StateSnapshot};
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
				self.api_token.as_ref().is_some_and(|token| !token.is_empty()),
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
		anyhow::ensure!(!token.is_empty(), "API token must not be empty");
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
		.route("/scenes/{id}/take", post(take_scene))
		.route("/scenes/{id}/cut", post(cut_scene))
		.route("/scenes/{id}/off-air", post(off_air_scene))
		.route("/scenes/{id}/items", post(add_scene_item))
		.route("/scenes/{id}/frame", get(scene_frame))
		.route("/items/{id}", patch(update_item).delete(delete_item))
		.route("/top/items", post(add_top_item))
		.route("/top/items/{id}", patch(update_top_item).delete(delete_top_item))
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
		let query = url::form_urlencoded::Serializer::new(String::new())
			.append_pair("token", &token)
			.finish();
		let url = format!("{scheme}://{addr}/?{query}");
		tracing::info!(%url, "open the producer UI");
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
			.then(|| query_token(request.uri().query()).or_else(|| websocket_protocol_token(request.headers())))
			.flatten()
	});
	let valid_api = state
		.config
		.api_token
		.as_deref()
		.is_some_and(|token| Some(token) == supplied.as_deref());
	let valid_preview = (path == "/preview" || path.starts_with("/preview/"))
		&& state
			.config
			.preview_token
			.as_deref()
			.is_some_and(|token| Some(token) == supplied.as_deref());
	if valid_api || valid_preview {
		let mut request = request;
		request.extensions_mut().insert(if valid_preview && !valid_api {
			Credential::Preview
		} else {
			Credential::Api
		});
		return next.run(request).await;
	}
	(
		StatusCode::UNAUTHORIZED,
		[(header::WWW_AUTHENTICATE, "Bearer")],
		"unauthorized\n",
	)
		.into_response()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Credential {
	Api,
	Preview,
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
	let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
	let (scheme, token) = value.split_once(' ')?;
	if !scheme.eq_ignore_ascii_case("bearer") {
		return None;
	}
	let token = token.trim();
	(!token.is_empty() && !token.chars().any(char::is_whitespace)).then(|| token.to_owned())
}

fn query_token(query: Option<&str>) -> Option<String> {
	url::form_urlencoded::parse(query?.as_bytes())
		.find_map(|(key, value)| (key == "token" && !value.is_empty()).then(|| value.into_owned()))
}

fn websocket_protocol_token(headers: &HeaderMap) -> Option<String> {
	headers
		.get("sec-websocket-protocol")
		.and_then(|value| value.to_str().ok())
		.and_then(|value| {
			value
				.split(',')
				.map(str::trim)
				.find(|value| !value.is_empty() && !value.eq_ignore_ascii_case("bearer"))
				.map(str::to_owned)
		})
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
		Err(_) => return (StatusCode::SERVICE_UNAVAILABLE, "too many WebSocket clients\n").into_response(),
	};
	let upgrade = if headers
		.get("sec-websocket-protocol")
		.and_then(|value| value.to_str().ok())
		.is_some_and(|value| value.split(',').any(|part| part.trim().eq_ignore_ascii_case("bearer")))
	{
		upgrade.protocols(["bearer"])
	} else {
		upgrade
	};
	upgrade
		.on_upgrade(move |mut socket| async move {
			let _permit = permit;
			let mut snapshot = state.engine.subscribe();
			let first = ApiState::from_snapshot(&snapshot.borrow().clone());
			let mut revision = first.revision;
			if socket
				.send(axum::extract::ws::Message::Text(
					serde_json::to_string(&WsState {
						kind: "state",
						state: first,
					})
					.unwrap_or_default()
					.into(),
				))
				.await
				.is_err()
			{
				return;
			}
			let mut tick = kio::clock::interval(Duration::from_millis(60));
			tick.set_missed_tick_behavior(kio::clock::MissedTickBehavior::Skip);
			loop {
				tokio::select! {
					changed = snapshot.changed() => {
						if changed.is_err() { break }
						let state = ApiState::from_snapshot(&snapshot.borrow().clone());
						if state.revision != revision {
							revision = state.revision;
							let text = match serde_json::to_string(&WsState { kind: "state", state }) { Ok(text) => text, Err(_) => break };
							if socket.send(axum::extract::ws::Message::Text(text.into())).await.is_err() { break }
						}
					},
					_ = tick.tick() => {
						let state = ApiState::from_snapshot(&snapshot.borrow().clone());
						// The pending change delivers a new revision whole, before any of its ticks.
						if state.revision != revision { continue }
						let tick = WsTick {
							kind: "tick",
							revision: state.revision,
							sources: state.sources,
							peak_audio_levels: state.peak_audio_levels,
							health: state.health,
							live: state.live,
						};
						let text = match serde_json::to_string(&tick) { Ok(text) => text, Err(_) => break };
						if socket.send(axum::extract::ws::Message::Text(text.into())).await.is_err() { break }
					}
					message = socket.recv() => if message.is_none() { break },
				}
			}
		})
		.into_response()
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
	let scene = scene_id(&state.engine.snapshot(), &id)?;
	thumbnail(&state, Thumbnail::Scene(scene)).await
}

async fn source_frame(State(state): State<ServerState>, Path(name): Path<String>) -> Result<Response, ApiError> {
	if !state.engine.snapshot().collection.sources.contains_key(&name) {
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
	pub fn from_snapshot(snapshot: &StateSnapshot) -> Self {
		let sources = snapshot
			.collection
			.sources
			.iter()
			.map(|(name, source)| {
				let runtime = snapshot.sources.get(name);
				(name.clone(), ApiSourceState::new(source, runtime))
			})
			.collect();
		Self {
			version: 1,
			revision: snapshot.revision,
			collection: ApiCollection::from_collection(&snapshot.collection),
			program_scene: snapshot.program_scene.map(SceneId::as_u64),
			off_air_scene: snapshot.off_air_scene.map(SceneId::as_u64),
			undo: snapshot.undo.clone(),
			redo: snapshot.redo.clone(),
			sources,
			guests: snapshot.guests.clone(),
			peak_audio_levels: snapshot.peak_audio_levels.clone(),
			live: live_name(snapshot.live),
			health: ApiHealth::from_snapshot(&snapshot.health),
			destinations: snapshot.destinations.clone(),
			recording: snapshot.recording.clone(),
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
	pub video: BTreeMap<String, Video>,
}

impl ApiCollection {
	fn from_collection(collection: &Collection) -> Self {
		Self {
			canvas: collection.canvas,
			transition: collection.transition.clone(),
			scenes: collection.scenes.iter().map(ApiScene::from_scene).collect(),
			top: collection.top.iter().map(ApiItem::from_item).collect(),
			sources: collection
				.sources
				.iter()
				.map(|(name, source)| (name.clone(), redact_source(source)))
				.collect(),
			audio: collection.audio.clone(),
			video: collection.video.clone(),
		}
	}
}

fn redact_source(source: &Source) -> Source {
	match source {
		Source::Broadcast { path } => Source::Broadcast {
			path: redact_text(path),
		},
		_ => source.clone(),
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
			id: scene.id.as_u64(),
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
			id: item.id.as_u64(),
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

#[derive(Debug, Deserialize, Default)]
struct ScenePatch {
	name: Option<String>,
	index: Option<usize>,
}
#[derive(Debug, Deserialize)]
struct CreateScene {
	name: String,
	#[serde(default)]
	index: Option<usize>,
}
#[derive(Debug, Deserialize)]
struct ItemInput {
	source: String,
	rect: Rect,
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
}
#[derive(Debug, Deserialize, Default)]
struct ItemPatch {
	source: Option<String>,
	rect: Option<Rect>,
	visible: Option<bool>,
	locked: Option<bool>,
	shape: Option<Shape>,
	crop: Option<Crop>,
	filters: Option<Vec<Filter>>,
	index: Option<usize>,
	/// Consecutive edits sharing this undo as one, such as the steps of a drag.
	gesture: Option<u64>,
}
#[derive(Debug, Deserialize, Default)]
struct AudioPatch {
	heard: Option<bool>,
	gain: Option<f32>,
	muted: Option<bool>,
	pan: Option<f32>,
	delay: Option<serde_json::Value>,
	/// As an item's.
	gesture: Option<u64>,
}
#[derive(Debug, Deserialize, Default)]
struct ShowPatch {
	width: Option<u32>,
	height: Option<u32>,
	framerate: Option<u32>,
	transition: Option<Transition>,
}

fn item_from_input(input: ItemInput) -> Item {
	Item {
		id: Id::fresh(),
		source: input.source,
		rect: input.rect,
		visible: input.visible.unwrap_or(true),
		locked: input.locked.unwrap_or(false),
		shape: input.shape.unwrap_or_default(),
		crop: input.crop.unwrap_or_default(),
		filters: input.filters.unwrap_or_default(),
	}
}
fn patch_item(mut item: Item, patch: ItemPatch) -> Item {
	if let Some(value) = patch.source {
		item.source = value;
	}
	if let Some(value) = patch.rect {
		item.rect = value;
	}
	if let Some(value) = patch.visible {
		item.visible = value;
	}
	if let Some(value) = patch.locked {
		item.locked = value;
	}
	if let Some(value) = patch.shape {
		item.shape = value;
	}
	if let Some(value) = patch.crop {
		item.crop = value;
	}
	if let Some(value) = patch.filters {
		item.filters = value;
	}
	item
}

fn scene_id(snapshot: &StateSnapshot, value: &str) -> Result<SceneId, ApiError> {
	let id = value
		.parse::<u64>()
		.map_err(|_| ApiError::bad_request("invalid scene id"))?;
	snapshot
		.collection
		.scene_by_id(SceneId::from_u64(id))
		.map(|scene| scene.id)
		.ok_or_else(|| ApiError::not_found("scene not found"))
}
fn item_layer(snapshot: &StateSnapshot, value: &str) -> Result<(LayerId, usize), ApiError> {
	let id = Id::from_u64(
		value
			.parse::<u64>()
			.map_err(|_| ApiError::bad_request("invalid item id"))?,
	);
	let layer = snapshot
		.collection
		.layer_of_item(id)
		.ok_or_else(|| ApiError::not_found("item not found"))?;
	let index = snapshot
		.collection
		.index_of_item(layer, id)
		.ok_or_else(|| ApiError::not_found("item not found"))?;
	Ok((layer, index))
}
fn layer(layer: LayerId, collection: &Collection) -> Result<Layer, ApiError> {
	collection
		.layer_by_id(layer)
		.ok_or_else(|| ApiError::not_found("layer not found"))
}
async fn edit(engine: &Engine, draft: Draft) -> Result<Json<ApiState>, ApiError> {
	edit_gesture(engine, draft, None).await
}
async fn edit_gesture(engine: &Engine, draft: Draft, gesture: Option<u64>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = engine
		.apply_edit(draft.finish().map_err(ApiError::bad_request)?, gesture)
		.await
		.map_err(ApiError::bad_request)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}

async fn create_scene(
	State(state): State<ServerState>,
	Json(input): Json<CreateScene>,
) -> Result<Json<ApiState>, ApiError> {
	let snapshot = state.engine.snapshot();
	let index = input
		.index
		.unwrap_or(snapshot.collection.scenes.len())
		.min(snapshot.collection.scenes.len());
	let mut draft = snapshot.collection.draft("Create scene");
	draft
		.insert_scene(index, Scene::new(input.name))
		.map_err(ApiError::bad_request)?;
	edit(&state.engine, draft).await
}
async fn update_scene(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	Json(patch): Json<ScenePatch>,
) -> Result<Json<ApiState>, ApiError> {
	let snapshot = state.engine.snapshot();
	let scene_id = scene_id(&snapshot, &id)?;
	let index = snapshot
		.collection
		.scenes
		.iter()
		.position(|scene| scene.id == scene_id)
		.unwrap();
	let mut draft = snapshot.collection.draft("Update scene");
	if let Some(name) = patch.name {
		draft.rename_scene(index, name).map_err(ApiError::bad_request)?;
	}
	if let Some(to) = patch.index {
		let to = to.min(snapshot.collection.scenes.len().saturating_sub(1));
		if to != index {
			draft.move_scene(index, to).map_err(ApiError::bad_request)?;
		}
	}
	edit(&state.engine, draft).await
}
async fn delete_scene(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = state.engine.snapshot();
	let scene_id = scene_id(&snapshot, &id)?;
	let index = snapshot
		.collection
		.scenes
		.iter()
		.position(|scene| scene.id == scene_id)
		.unwrap();
	let mut draft = snapshot.collection.draft("Delete scene");
	draft.remove_scene(index).map_err(ApiError::bad_request)?;
	edit(&state.engine, draft).await
}
async fn take_scene(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let id = scene_id(&state.engine.snapshot(), &id)?;
	let snapshot = state.engine.take(id).await.map_err(ApiError::bad_request)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn cut_scene(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = state
		.engine
		.cut(Some(scene_id(&state.engine.snapshot(), &id)?))
		.await
		.map_err(ApiError::bad_request)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn off_air_scene(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let scene = scene_id(&state.engine.snapshot(), &id)?;
	let result = state
		.engine
		.dispatch(Command::SetOffAir(Some(scene)))
		.await
		.map_err(ApiError::bad_request)?;
	let snapshot = command_snapshot(result)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn add_scene_item(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	Json(input): Json<ItemInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
	let snap = state.engine.snapshot();
	let scene = scene_id(&snap, &id)?;
	let name = snap.collection.scene_by_id(scene).unwrap().name.clone();
	let mut draft = snap.collection.draft("Add scene item");
	let index = draft.collection().scene(&name).map_or(0, |scene| scene.items.len());
	let item = item_from_input(input);
	let item_id = item.id.as_u64();
	draft
		.insert_item(&Layer::scene(name), index, item)
		.map_err(ApiError::bad_request)?;
	let response = edit(&state.engine, draft).await?.0;
	Ok(Json(serde_json::json!({"item_id": item_id, "state": response})))
}
async fn update_item(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	Json(patch): Json<ItemPatch>,
) -> Result<Json<ApiState>, ApiError> {
	update_item_inner(&state, &id, patch, false).await
}
async fn update_top_item(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	Json(patch): Json<ItemPatch>,
) -> Result<Json<ApiState>, ApiError> {
	update_item_inner(&state, &id, patch, true).await
}
async fn update_item_inner(
	state: &ServerState,
	id: &str,
	patch: ItemPatch,
	top_only: bool,
) -> Result<Json<ApiState>, ApiError> {
	let snap = state.engine.snapshot();
	let (layer_id, index) = item_layer(&snap, id)?;
	if top_only && layer_id != LayerId::Top {
		return Err(ApiError::not_found("top item not found"));
	}
	let item = snap
		.collection
		.item_by_id(layer_id, Id::from_u64(id.parse().unwrap()))
		.unwrap()
		.clone();
	let target = patch.index;
	let gesture = patch.gesture;
	let layer = layer(layer_id, &snap.collection)?;
	let mut draft = snap.collection.draft("Update item");
	draft
		.set_item(&layer, index, patch_item(item, patch))
		.map_err(ApiError::bad_request)?;
	if let Some(target) = target {
		let target = target.min(
			draft
				.collection()
				.items(&layer)
				.map_or(0, |items| items.len().saturating_sub(1)),
		);
		if target != index {
			draft.move_item(&layer, index, target).map_err(ApiError::bad_request)?;
		}
	}
	edit_gesture(&state.engine, draft, gesture).await
}
async fn delete_item(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	delete_item_inner(&state, &id, false).await
}
async fn delete_top_item(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let item_id = Id::from_u64(
		id.parse::<u64>()
			.map_err(|_| ApiError::bad_request("invalid item id"))?,
	);
	let snap = state.engine.snapshot();
	if snap.collection.index_of_item(LayerId::Top, item_id).is_none() {
		return Err(ApiError::not_found("top item not found"));
	}
	let snapshot = command_snapshot(
		state
			.engine
			.dispatch(Command::DeleteTopItem(item_id))
			.await
			.map_err(ApiError::bad_request)?,
	)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn delete_item_inner(state: &ServerState, id: &str, top_only: bool) -> Result<Json<ApiState>, ApiError> {
	let snap = state.engine.snapshot();
	let (layer_id, index) = item_layer(&snap, id)?;
	if top_only && layer_id != LayerId::Top {
		return Err(ApiError::not_found("top item not found"));
	}
	let mut draft = snap.collection.draft("Delete item");
	draft
		.remove_item(&layer(layer_id, &snap.collection)?, index)
		.map_err(ApiError::bad_request)?;
	edit(&state.engine, draft).await
}
async fn add_top_item(
	State(state): State<ServerState>,
	Json(input): Json<ItemInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
	let input = item_from_input(input);
	let item_id = input.id.as_u64();
	let snapshot = command_snapshot(
		state
			.engine
			.dispatch(Command::AddTopItem(input))
			.await
			.map_err(ApiError::bad_request)?,
	)?;
	let response = ApiState::from_snapshot(&snapshot);
	Ok(Json(serde_json::json!({"item_id": item_id, "state": response})))
}
async fn put_source(
	State(state): State<ServerState>,
	Path(name): Path<String>,
	Json(source): Json<Source>,
) -> Result<Json<ApiState>, ApiError> {
	let snap = state.engine.snapshot();
	let current = snap.collection.sources.get(&name);
	let mut draft = snap.collection.draft(format!("Set source `{name}`"));
	if let (Some(Source::Text(_)), Source::Text(text)) = (current, &source) {
		draft.set_text(&name, text.clone()).map_err(ApiError::bad_request)?;
	} else {
		let has_audio = source.has_audio();
		draft.set_source(&name, Some(source)).map_err(ApiError::bad_request)?;
		if !has_audio {
			draft.set_audio(&name, None).map_err(ApiError::bad_request)?;
		}
	}
	edit(&state.engine, draft).await
}
async fn delete_source(State(state): State<ServerState>, Path(name): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let snap = state.engine.snapshot();
	let mut draft = snap.collection.draft(format!("Delete source `{name}`"));
	draft.remove_source(&name).map_err(ApiError::bad_request)?;
	edit(&state.engine, draft).await
}
async fn update_audio(
	State(state): State<ServerState>,
	Path(source): Path<String>,
	Json(patch): Json<AudioPatch>,
) -> Result<Json<ApiState>, ApiError> {
	if patch.heard == Some(false) && patch.muted != Some(true) {
		return Err(ApiError::bad_request(
			"clearing heard requires muted=true in the same edit",
		));
	}
	let snap = state.engine.snapshot();
	let mut audio = snap.collection.audio.get(&source).cloned().unwrap_or_default();
	if let Some(value) = patch.heard {
		audio.heard = value;
	}
	if let Some(value) = patch.gain {
		audio.gain = value;
	}
	if let Some(value) = patch.muted {
		audio.muted = value;
	}
	if let Some(value) = patch.pan {
		audio.pan = value;
	}
	if let Some(value) = patch.delay {
		audio.delay = parse_delay(value)?;
	}
	let mut draft = snap.collection.draft(format!("Set audio for `{source}`"));
	draft.set_audio(&source, Some(audio)).map_err(ApiError::bad_request)?;
	edit_gesture(&state.engine, draft, patch.gesture).await
}
fn parse_delay(value: serde_json::Value) -> Result<Duration, ApiError> {
	match value {
		serde_json::Value::Number(value) => Ok(Duration::from_millis(
			value
				.as_u64()
				.ok_or_else(|| ApiError::bad_request("delay must be milliseconds"))?,
		)),
		serde_json::Value::String(value) => {
			humantime::parse_duration(&value).map_err(|_| ApiError::bad_request("invalid audio delay"))
		}
		_ => Err(ApiError::bad_request("delay must be milliseconds or a duration string")),
	}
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
		.map_err(ApiError::bad_request)?;
	let snapshot = command_snapshot(result)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn update_show(
	State(state): State<ServerState>,
	Json(patch): Json<ShowPatch>,
) -> Result<Json<ApiState>, ApiError> {
	let snap = state.engine.snapshot();
	let mut draft = snap.collection.draft("Update show");
	if patch.width.is_some() || patch.height.is_some() || patch.framerate.is_some() {
		let mut canvas = snap.collection.canvas;
		if let Some(value) = patch.width {
			canvas.width = value;
		}
		if let Some(value) = patch.height {
			canvas.height = value;
		}
		if let Some(value) = patch.framerate {
			canvas.framerate = value;
		}
		draft.set_canvas(canvas).map_err(ApiError::bad_request)?;
	}
	if let Some(transition) = patch.transition {
		draft.set_transition(transition).map_err(ApiError::bad_request)?;
	}
	edit(&state.engine, draft).await
}
async fn undo(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let (_, snapshot) = state.engine.undo().await.map_err(ApiError::bad_request)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn redo(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let (_, snapshot) = state.engine.redo().await.map_err(ApiError::bad_request)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn panic(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = state.engine.panic().await.map_err(ApiError::bad_request)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn start_live(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = command_snapshot(
		state
			.engine
			.dispatch(Command::GoLive)
			.await
			.map_err(ApiError::bad_request)?,
	)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
async fn stop_live(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let snapshot = command_snapshot(
		state
			.engine
			.dispatch(Command::EndStream)
			.await
			.map_err(ApiError::bad_request)?,
	)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
fn command_snapshot(result: crate::engine::CommandResult) -> Result<Arc<StateSnapshot>, ApiError> {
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
	{
		return StatusCode::NOT_FOUND.into_response();
	}
	let file = root.join(path);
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
			([(header::CONTENT_TYPE, mime)], bytes).into_response()
		}
		Err(_) => StatusCode::NOT_FOUND.into_response(),
	}
}

#[derive(Debug)]
struct ApiError {
	status: StatusCode,
	message: &'static str,
}
impl ApiError {
	fn bad_request(_: impl std::fmt::Display) -> Self {
		Self {
			status: StatusCode::BAD_REQUEST,
			message: "invalid control request",
		}
	}
	fn not_found(_: &'static str) -> Self {
		Self {
			status: StatusCode::NOT_FOUND,
			message: "not found",
		}
	}
	fn internal(_: &'static str) -> Self {
		Self {
			status: StatusCode::INTERNAL_SERVER_ERROR,
			message: "control API failure",
		}
	}
}
impl IntoResponse for ApiError {
	fn into_response(self) -> Response {
		(self.status, Json(serde_json::json!({"error": self.message}))).into_response()
	}
}

#[cfg(test)]
mod test;
