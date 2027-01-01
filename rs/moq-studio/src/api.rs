//! Authenticated HTTP and WebSocket control surface for the headless mixer.
//!
//! The router is deliberately an adapter over [`crate::engine::Engine`].  It
//! never mutates a collection directly and never exposes relay credentials.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, patch, post, put};
use axum::{Json, Router};
use hyper_util::rt::TokioIo;
use kio::clock::Instant;
use moq_scene::{
	Audio, Canvas, Collection, Crop, Filter, Id, Item, LayerId, Rect, Scene, SceneId, Shape, Source, Thumbnail,
	Transition,
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;
use tower_http::cors::CorsLayer;

use crate::engine::edit::{AudioPatch, CreateScene, ItemPatch, Mutation, Rejected, ScenePatch, ShowPatch};
use crate::engine::{
	Command, Engine, HealthSnapshot, LiveState, OpsState, PlaybackState, SourceSnapshot, TelemetrySnapshot,
};

mod guests;
mod outputs;
#[cfg(test)]
mod test;

/// Maximum JSON mutation body accepted by the control API.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// Shared limit for authenticated control and preview WebSockets.
pub const MAX_WS_CLIENTS: usize = 32;
/// Maximum number of MoQ handshakes that may wait for an in-band preview ticket.
const MAX_MOQ_HANDSHAKES: usize = 64;
const MOQ_SETUP_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_WEB_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// HTTP server configuration.
#[derive(Clone)]
pub struct ApiConfig {
	pub listen: SocketAddr,
	pub api_token: Option<String>,
	pub tls_cert: Option<PathBuf>,
	pub tls_key: Option<PathBuf>,
	pub allow_insecure_http: bool,
	pub cors_origin: Option<String>,
	pub web_dir: Option<PathBuf>,
}

impl Default for ApiConfig {
	fn default() -> Self {
		Self {
			listen: SocketAddr::from(([127, 0, 0, 1], 8080)),
			api_token: None,
			tls_cert: None,
			tls_key: None,
			allow_insecure_http: false,
			cors_origin: None,
			web_dir: None,
		}
	}
}

impl ApiConfig {
	fn loopback(&self) -> bool {
		self.listen.ip().is_loopback()
	}

	/// Validate transport security and resolve a loopback token.
	pub fn resolve_token(&mut self) -> anyhow::Result<String> {
		validate_cors_origin(self.cors_origin.as_deref())?;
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
	moq_handshakes: Arc<Semaphore>,
	moq_admission: moq_tokio::server::Admission,
	preview_tickets: Arc<Mutex<BTreeMap<String, Instant>>>,
}

const PREVIEW_TICKET_TTL: Duration = Duration::from_secs(60);
// Room for a current ticket and a reconnect per WebSocket client.
const MAX_PREVIEW_TICKETS: usize = 2 * MAX_WS_CLIENTS;
const PREVIEW_PATH: &str = "/api/v1/moq";

#[derive(Clone, Debug, Serialize)]
struct PreviewDescriptor {
	mode: &'static str,
	url: &'static str,
	program: &'static str,
	off_air: &'static str,
	frame: &'static str,
	token: String,
}

impl ServerState {
	fn new(engine: Engine, config: ApiConfig) -> Self {
		Self {
			engine,
			config: Arc::new(config),
			ws_clients: Arc::new(Semaphore::new(MAX_WS_CLIENTS)),
			moq_handshakes: Arc::new(Semaphore::new(MAX_MOQ_HANDSHAKES)),
			moq_admission: Default::default(),
			preview_tickets: Arc::default(),
		}
	}
}

/// Build the API and optional static web router.
pub fn router(engine: Engine, mut config: ApiConfig) -> anyhow::Result<Router> {
	if let Some(web_dir) = &mut config.web_dir {
		*web_dir = std::fs::canonicalize(&*web_dir).context("opening --web-dir")?;
	}
	validate_cors_origin(config.cors_origin.as_deref())?;
	build_router(ServerState::new(engine, config))
}

fn build_router(state: ServerState) -> anyhow::Result<Router> {
	let reads = Router::new()
		.route("/state", get(state_handler))
		.route("/ws", get(ws_handler))
		.route("/preview", get(preview_handler))
		.route("/preview/frame", get(preview_frame_handler))
		.route("/scenes/{id}/frame", get(scene_frame))
		.route("/sources/{id}/frame", get(source_frame));
	// Each of these takes a ControlQuery, so any of them can be conditional.
	let edits = Router::new()
		.route("/scenes", post(create_scene))
		.route("/scenes/{id}", patch(update_scene).delete(delete_scene))
		.route("/scenes/{id}/duplicate", post(duplicate_scene))
		.route("/scenes/{id}/items", post(add_scene_item))
		.route("/items/{id}", patch(update_item).delete(delete_item))
		.route("/top/items", post(add_top_item))
		.route("/sources/{name}", put(put_source).delete(delete_source))
		.route("/audio/{source}", patch(update_audio))
		.route("/show", patch(update_show));
	let commands = Router::new()
		.route("/scenes/{id}/take", post(take_scene))
		.route("/scenes/{id}/cut", post(cut_scene))
		.route("/scenes/{id}/off-air", post(off_air_scene))
		.route("/sources/{id}/play", post(play_source))
		.route("/sources/{id}/stop", post(stop_source))
		.route("/undo", post(undo))
		.route("/redo", post(redo))
		.route("/panic", post(panic))
		.route("/live/start", post(start_live))
		.route("/live/stop", post(stop_live))
		.merge(guests::routes())
		.merge(outputs::router())
		.route_layer(middleware::from_fn(reject_query));
	let protected = reads
		.merge(edits)
		.merge(commands)
		.layer(middleware::from_fn_with_state(state.clone(), authenticate))
		.layer(DefaultBodyLimit::max(MAX_BODY_BYTES));

	let mut app = Router::new()
		.route("/api/v1/health", get(health_handler))
		.route(PREVIEW_PATH, any(moq_handler))
		.nest("/api/v1", protected);
	if state.config.web_dir.is_some() {
		app = app
			.route("/", get(web_index))
			.route("/join", get(web_join))
			.route("/join/", get(web_join))
			.route("/api/v1/{*path}", any(|| async { StatusCode::NOT_FOUND }))
			.route("/{*path}", get(web_asset));
	}
	let app = if let Some(origin) = &state.config.cors_origin {
		let origin = origin
			.parse::<url::Url>()
			.context("invalid --cors-origin")?
			.origin()
			.ascii_serialization()
			.parse::<HeaderValue>()
			.context("invalid --cors-origin")?;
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

/// Serve the configured router. TLS is used whenever both certificate paths are supplied.
pub async fn serve(engine: Engine, mut config: ApiConfig) -> anyhow::Result<()> {
	let token = config.resolve_token()?;
	let addr = config.listen;
	let cert = config.tls_cert.clone();
	let key = config.tls_key.clone();
	let app = router(engine.clone(), config)?;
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
		println!("moq-studio control API ready at {scheme}://{addr}/#{fragment}");
	}
	if let (Some(cert), Some(key)) = (cert, key) {
		let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key)
			.await
			.context("cannot load API TLS certificate and key")?;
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
		serve_http(listener, app, shutdown_signal(engine)).await
	}
}

async fn serve_http(
	listener: tokio::net::TcpListener,
	app: Router,
	stop: impl Future<Output = ()>,
) -> anyhow::Result<()> {
	let (shutdown, signal) = tokio::sync::oneshot::channel();
	let server = axum::serve(listener, app)
		.with_graceful_shutdown(async move {
			let _ = signal.await;
		})
		.into_future();
	tokio::pin!(server);
	tokio::select! {
		result = &mut server => result.context("API server failed"),
		_ = stop => {
			let _ = shutdown.send(());
			match kio::clock::timeout(Duration::from_secs(5), &mut server).await {
				Ok(result) => result.context("API server failed"),
				Err(_) => {
					tracing::warn!("API server did not finish graceful shutdown within 5 seconds");
					Ok(())
				}
			}
		}
	}
}

fn upgrade_key(request: &Request<Body>) -> Option<HeaderValue> {
	let headers = request.headers();
	let lists = |name: header::HeaderName, token: &str| {
		headers.get_all(name).iter().any(|value| {
			value
				.as_bytes()
				.split(|&b| b == b',')
				.any(|item| item.trim_ascii().eq_ignore_ascii_case(token.as_bytes()))
		})
	};
	(request.version() == axum::http::Version::HTTP_11
		&& request.method() == axum::http::Method::GET
		&& lists(header::CONNECTION, "upgrade")
		&& lists(header::UPGRADE, "websocket")
		&& headers.get(header::SEC_WEBSOCKET_VERSION).is_some_and(|v| v == "13")
		&& request.extensions().get::<hyper::upgrade::OnUpgrade>().is_some())
	.then(|| headers.get(header::SEC_WEBSOCKET_KEY).cloned())
	.flatten()
}

fn request_url(uri: &axum::http::Uri, headers: &HeaderMap) -> Option<url::Url> {
	let authority = match uri.authority() {
		Some(authority) => authority.clone(),
		None => axum::http::uri::Authority::try_from(headers.get(header::HOST)?.as_bytes()).ok()?,
	};
	let path = uri.path();
	if uri.query().is_some() || authority.as_str().contains('@') || !path.starts_with('/') {
		return None;
	}
	let url = url::Url::parse(&format!("ws://{authority}{path}")).ok()?;
	(url.has_host() && url.username().is_empty() && url.password().is_none() && url.fragment().is_none()).then_some(url)
}

fn switching_protocols(key: &HeaderValue, protocol: &str) -> Response {
	Response::builder()
		.status(StatusCode::SWITCHING_PROTOCOLS)
		.header(header::CONNECTION, "upgrade")
		.header(header::UPGRADE, "websocket")
		.header(
			header::SEC_WEBSOCKET_ACCEPT,
			tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes()),
		)
		.header(header::SEC_WEBSOCKET_PROTOCOL, protocol)
		.body(Body::empty())
		.expect("valid websocket response")
}

fn supported_subprotocols(versions: &moq_net::Versions) -> Vec<String> {
	let mut out = Vec::new();
	for alpn in versions.alpns() {
		for &qmux in qmux::Version::ALL {
			if !versions
				.iter()
				.find(|version| version.alpn() == alpn)
				.is_some_and(|v| v.is_lite() || qmux.uses_records())
			{
				continue;
			}
			let entry = format!("{}{alpn}", qmux.prefix());
			if !out.contains(&entry) {
				out.push(entry);
			}
		}
	}
	out.extend(qmux::Version::ALL.iter().map(|version| version.alpn().to_owned()));
	out
}

fn negotiate_subprotocol(headers: &HeaderMap, versions: &moq_net::Versions) -> Result<String, StatusCode> {
	let supported = supported_subprotocols(versions);
	supported
		.iter()
		.find(|value| {
			headers.get_all(header::SEC_WEBSOCKET_PROTOCOL).iter().any(|header| {
				header
					.as_bytes()
					.split(|&b| b == b',')
					.any(|item| item.trim_ascii() == value.as_bytes())
			})
		})
		.cloned()
		.ok_or(StatusCode::BAD_REQUEST)
}

async fn moq_handler(State(state): State<ServerState>, mut request: Request<Body>) -> Response {
	let Some(key) = upgrade_key(&request) else {
		return ApiError::bad_request("invalid WebSocket upgrade").into_response();
	};
	let protocol = match negotiate_subprotocol(request.headers(), &moq_net::Versions::default()) {
		Ok(protocol) => protocol,
		Err(_) => return ApiError::bad_request("unsupported WebSocket protocol").into_response(),
	};
	let Some(url) = request_url(request.uri(), request.headers()) else {
		return ApiError::bad_request("invalid WebSocket URL").into_response();
	};
	let handshake = match state.moq_handshakes.clone().try_acquire_owned() {
		Ok(permit) => permit,
		Err(_) => return ApiError::unavailable().into_response(),
	};
	let Some(active) = state.moq_admission.enter() else {
		return ApiError::unavailable().into_response();
	};
	let mut options = moq_tokio::websocket::Options::new(
		url,
		moq_net::Server::new()
			.with_versions(moq_net::Versions::default())
			.with_timeout(Some(MOQ_SETUP_TIMEOUT)),
		active,
	);
	options.link.alpn = Some(protocol.clone());
	let upgrade = hyper::upgrade::on(&mut request);
	tokio::spawn(async move {
		let upgraded = match upgrade.await {
			Ok(upgraded) => upgraded,
			Err(error) => {
				tracing::debug!(%error, "MoQ upgrade failed");
				return;
			}
		};
		let (setup, driver) = match moq_tokio::websocket::accept(TokioIo::new(upgraded), options).await {
			Ok(pair) => pair,
			Err(error) => {
				tracing::debug!(%error, "MoQ transport handshake failed");
				return;
			}
		};
		tokio::spawn(driver);
		let request = match setup.read().await {
			Ok(request) => request,
			Err(error) => {
				tracing::debug!(%error, "MoQ SETUP rejected");
				return;
			}
		};
		// SETUP carries an opaque credential. Never accept the control bearer or URL credentials.
		if request.role() == Some(moq_net::setup::Role::Publisher) {
			request.reject(moq_net::SessionError::Unauthorized);
			return;
		}
		let valid = request.token().is_some_and(|token| {
			let Ok(key) = std::str::from_utf8(&token.value) else {
				return false;
			};
			let tickets = state.preview_tickets.lock().unwrap();
			tickets.get(key).is_some_and(|expiry| *expiry > kio::clock::now())
		});
		if !valid {
			request.reject(moq_net::SessionError::Unauthorized);
			return;
		}
		let Some(token) = request.token().and_then(|token| std::str::from_utf8(&token.value).ok()) else {
			request.reject(moq_net::SessionError::Unauthorized);
			return;
		};
		let permit = match state.ws_clients.clone().try_acquire_owned() {
			Ok(permit) => permit,
			Err(_) => {
				request.reject(moq_net::SessionError::TooManyRequests);
				return;
			}
		};
		let consumed = consume_preview_ticket(&state.preview_tickets, token);
		if !consumed {
			request.reject(moq_net::SessionError::Unauthorized);
			return;
		}
		drop(handshake);
		// An absent subscriber still permits direct requests in MoQ. Advertise
		// and enforce a read-only grant even for bidirectional clients.
		let preview = state.engine.preview_origin();
		let mut grant = moq_net::auth::Grant::default();
		grant.publish = moq_net::Prefixes::new();
		grant.subscribe = preview.allowed();
		request.auth().authorize(&grant);
		let request = request.with_publisher(preview).without_subscriber();
		match request.ok().await {
			Ok(session) => {
				let _permit = permit;
				let _ = session.closed().await;
			}
			Err(error) => tracing::debug!(%error, "MoQ session rejected"),
		}
	});
	switching_protocols(&key, &protocol)
}

fn consume_preview_ticket(tickets: &Mutex<BTreeMap<String, Instant>>, token: &str) -> bool {
	let mut tickets = tickets.lock().unwrap();
	tickets.remove(token).is_some_and(|expiry| expiry > kio::clock::now())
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
	let supplied = bearer_token(request.headers()).or_else(|| {
		(request.uri().path() == "/ws")
			.then(|| websocket_protocol(request.headers()))
			.flatten()
			.map(|(_, token)| token)
	});
	let valid =
		state.config.api_token.as_deref().is_some_and(|expected| {
			supplied.is_some_and(|value| bool::from(expected.as_bytes().ct_eq(value.as_bytes())))
		});
	if valid {
		return next.run(request).await;
	}
	([(header::WWW_AUTHENTICATE, "Bearer")], ApiError::unauthorized()).into_response()
}

/// Unconditional commands read no query. Ignoring one would let a caller think
/// that `expected_revision` had guarded a live operation.
async fn reject_query(request: Request<Body>, next: Next) -> Response {
	if request.uri().query().is_some_and(|query| !query.is_empty()) {
		return ApiError::bad_request_message("this command takes no query parameters, including expected_revision")
			.into_response();
	}
	next.run(request).await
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
	let values: Vec<_> = headers
		.get_all(header::SEC_WEBSOCKET_PROTOCOL)
		.iter()
		.filter_map(|value| value.to_str().ok())
		.flat_map(|value| value.split(',').map(str::trim))
		.collect();
	if values.len() > 2 {
		return None;
	}
	for (index, token) in values.iter().enumerate() {
		if token.eq_ignore_ascii_case("bearer")
			&& let Some(credential) = values.get(index + 1).copied()
			&& !credential.is_empty()
			&& !credential.contains(char::is_whitespace)
		{
			return Some((token, credential));
		}
	}
	None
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
			let mut stream = WsStream::new(&state.engine);
			loop {
				let event = if stream.revision.is_none() {
					Some(WsEvent::State)
				} else {
					tokio::select! {
						change = stream.durable.changed() => change.ok().map(|_| WsEvent::State),
						change = stream.ops.changed() => change.ok().map(|_| WsEvent::Ops),
						change = stream.telemetry.changed() => change.ok().map(|_| WsEvent::Tick),
						message = socket.recv() => match message {
							Some(Ok(axum::extract::ws::Message::Text(text))) => Some(WsEvent::Command(text)),
							Some(Ok(axum::extract::ws::Message::Close(_))) | None | Some(Err(_)) => break,
							Some(Ok(_)) => continue,
						}
					}
				};
				let Some(event) = event else { break };
				let Some(text) = stream.frame(&state, event).await else {
					continue;
				};
				let Ok(text) = text else { break };
				if !matches!(
					kio::clock::timeout(
						Duration::from_secs(5),
						socket.send(axum::extract::ws::Message::Text(text.into())),
					)
					.await,
					Ok(Ok(()))
				) {
					break;
				}
			}
		})
		.into_response()
}

enum WsEvent {
	State,
	Ops,
	Tick,
	Command(axum::extract::ws::Utf8Bytes),
}

/// One serialized frame per selected event. Watch notifications can coalesce,
/// while a command always gets its own reply before selecting another event.
struct WsStream {
	durable: tokio::sync::watch::Receiver<Arc<crate::engine::ShowState>>,
	ops: tokio::sync::watch::Receiver<Arc<OpsState>>,
	telemetry: tokio::sync::watch::Receiver<Arc<TelemetrySnapshot>>,
	revision: Option<u64>,
	ops_revision: Option<u64>,
}

impl WsStream {
	fn new(engine: &Engine) -> Self {
		Self {
			durable: engine.subscribe_show(),
			ops: engine.subscribe_ops(),
			telemetry: engine.subscribe(),
			revision: None,
			ops_revision: None,
		}
	}

	async fn frame(&mut self, state: &ServerState, event: WsEvent) -> Option<serde_json::Result<String>> {
		Some(match event {
			WsEvent::Command(text) => serde_json::to_string(&ws_dispatch(state, text.as_bytes()).await),
			WsEvent::State => {
				// The durable watch is notified after telemetry. Read it first,
				// then use the serialized sample's revision as the marker.
				self.durable.borrow_and_update();
				let sample = self.telemetry.borrow_and_update().clone();
				if self.revision == Some(sample.show.revision) {
					return None;
				}
				if self.revision.is_none() {
					self.ops_revision = Some(sample.ops.ops_revision);
				}
				self.revision = Some(sample.show.revision);
				serde_json::to_string(&WsState {
					kind: "state",
					state: ApiState::from_snapshot(&sample),
				})
			}
			WsEvent::Ops => {
				let snapshot = self.ops.borrow_and_update().clone();
				if self.ops_revision == Some(snapshot.ops_revision) {
					return None;
				}
				self.ops_revision = Some(snapshot.ops_revision);
				serde_json::to_string(&WsOps::new(&snapshot))
			}
			WsEvent::Tick => {
				let sample = self.telemetry.borrow_and_update().clone();
				if self.revision != Some(sample.show.revision) {
					return None;
				}
				serde_json::to_string(&WsTick::new(&sample))
			}
		})
	}
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsCommandFrame {
	#[serde(rename = "type")]
	kind: String,
	id: String,
	op: String,
	#[serde(default = "empty_params_value")]
	params: serde_json::Value,
}

fn empty_params_value() -> serde_json::Value {
	serde_json::json!({})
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
	ops_revision: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	result: Option<serde_json::Value>,
	#[serde(skip_serializing_if = "Option::is_none")]
	error: Option<ApiErrorBody>,
}

fn empty_params(params: &serde_json::Value) -> Result<(), ApiError> {
	if params.as_object().is_some_and(|fields| fields.is_empty()) {
		Ok(())
	} else {
		Err(ApiError::bad_request("this command takes no parameters"))
	}
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsItemCommand {
	id: u64,
	patch: ItemPatch,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsAudioCommand {
	name: String,
	patch: AudioPatch,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsSceneCommand {
	id: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsDuplicateCommand {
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
	id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WsScenePatchCommand {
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
	Ok(Condition { expected_revision })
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
				ops_revision: None,
				result: None,
				error: Some(ApiError::bad_request("invalid WebSocket command").body),
			};
		}
	};
	if frame.id.len() > 128 || frame.id.chars().any(char::is_control) {
		return WsAck {
			kind: "ack",
			id: String::new(),
			ok: false,
			revision: None,
			ops_revision: None,
			result: None,
			error: Some(ApiError::bad_request("invalid WebSocket command id").body),
		};
	}
	let id = frame.id;
	let result = ws_command(state, &frame.op, frame.params).await;
	match result {
		Ok((snapshot, result)) => WsAck {
			kind: "ack",
			id,
			ok: true,
			revision: Some(snapshot.show.revision),
			ops_revision: Some(snapshot.ops.ops_revision),
			result,
			error: None,
		},
		Err(error) => WsAck {
			kind: "ack",
			id,
			ok: false,
			revision: None,
			ops_revision: None,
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
	let conditional = matches!(
		op,
		"patch_item"
			| "patch_audio"
			| "create_scene"
			| "duplicate_scene"
			| "patch_scene"
			| "delete_scene"
			| "add_item"
			| "delete_item"
			| "put_source"
			| "delete_source"
			| "patch_show"
	);
	if !conditional && params.get("expected_revision").is_some() {
		return Err(ApiError::bad_request_message(
			"expected_revision is not supported by this command",
		));
	}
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
				Mutation::PatchItem(Id::from_u64(input.id), input.patch),
			)
			.await?
		}
		"patch_audio" => {
			let input: WsAudioCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(state.clone(), condition, Mutation::PatchAudio(input.name, input.patch)).await?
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
			if input.top && input.scene.is_some() {
				return Err(ApiError::bad_request("scene and top are mutually exclusive"));
			}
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
			dispatch_edit(state.clone(), condition, Mutation::DeleteItem(Id::from_u64(input.id))).await?
		}
		"put_source" => {
			let input: WsSourceCommand = serde_json::from_value(params).map_err(ApiError::bad_request)?;
			dispatch_edit(
				state.clone(),
				condition,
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
		"undo" => {
			empty_params(&params)?;
			state.engine.undo().await.map_err(ApiError::command)?.1
		}
		"redo" => {
			empty_params(&params)?;
			state.engine.redo().await.map_err(ApiError::command)?.1
		}
		"panic" => {
			empty_params(&params)?;
			state.engine.panic().await.map_err(ApiError::command)?
		}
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

#[derive(Debug, Serialize)]
struct WsOps {
	#[serde(rename = "type")]
	kind: &'static str,
	ops_revision: u64,
	guests: crate::guests::Roster,
	destinations: Vec<crate::engine::DestinationStatus>,
	recording: Option<crate::record::Status>,
}

impl WsOps {
	fn new(ops: &OpsState) -> Self {
		Self {
			kind: "ops",
			ops_revision: ops.ops_revision,
			guests: ops.guests.clone(),
			destinations: ops.destinations.clone(),
			recording: ops.recording.clone(),
		}
	}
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

async fn preview_handler(State(state): State<ServerState>) -> Response {
	let now = kio::clock::now();
	let ticket = format!("{:032x}{:016x}", rand::random::<u128>(), rand::random::<u64>());
	let mut tickets = state.preview_tickets.lock().unwrap();
	tickets.retain(|_, expiry| *expiry > now);
	if tickets.len() >= MAX_PREVIEW_TICKETS
		&& let Some(oldest) = tickets
			.iter()
			.min_by_key(|(_, expiry)| **expiry)
			.map(|(key, _)| key.clone())
	{
		tickets.remove(&oldest);
	}
	tickets.insert(ticket.clone(), now.saturating_add(PREVIEW_TICKET_TTL));
	no_store_json(PreviewDescriptor {
		mode: "moq",
		url: PREVIEW_PATH,
		program: "program",
		off_air: "off-air",
		frame: "/api/v1/preview/frame",
		token: ticket,
	})
}

fn no_store_json<T: Serialize>(value: T) -> Response {
	let mut response = Json(value).into_response();
	response
		.headers_mut()
		.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	response
}

async fn preview_frame_handler(State(state): State<ServerState>) -> Result<Response, ApiError> {
	let (_, jpeg) = state
		.engine
		.preview_frame()
		.await
		.map_err(|_| ApiError::internal("preview rendering failed"))?;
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
	let jpeg = state
		.engine
		.thumbnail(thumbnail)
		.await
		.map_err(|_| ApiError::internal("thumbnail rendering failed"))?;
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
pub struct ApiState {
	pub version: u32,
	pub revision: u64,
	pub ops_revision: u64,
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
			ops_revision: snapshot.ops.ops_revision,
			collection,
			program_scene: show.program_scene.map(SceneId::as_u64),
			off_air_scene: show.off_air_scene.map(SceneId::as_u64),
			undo: show.undo.clone(),
			redo: show.redo.clone(),
			sources: tick.sources,
			guests: snapshot.ops.guests.clone(),
			peak_audio_levels: tick.peak_audio_levels,
			live: tick.live,
			health: tick.health,
			destinations: snapshot.ops.destinations.clone(),
			recording: snapshot.ops.recording.clone(),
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
	// Classify a whole word before replacing it. Decoding the output itself
	// could expose the tail of a credential containing %20 or %26, or emit
	// control characters. Keep harmless diagnostics byte-for-byte intact.
	let mut output = String::with_capacity(value.len());
	let mut credential = false;
	for part in value.split_inclusive(char::is_whitespace) {
		let word = part.trim_end();
		if !word.is_empty() {
			let normalized = decode_marker(word);
			let scheme = auth_scheme(&normalized) || (credential && normalized.trim().is_empty());
			let inline_auth = inline_auth_credential(&normalized);
			let sensitive = [
				"bearer ",
				"bearer+",
				"bearer\t",
				"basic ",
				"basic+",
				"basic\t",
				"rtmp://",
				"rtmps://",
				"token=",
				"jwt=",
				"secret=",
				"key=",
				"sig=",
				"signature=",
				"password=",
			]
			.iter()
			.any(|marker| normalized.contains(marker));
			if credential || scheme || inline_auth || sensitive || url_userinfo(word) || url_userinfo(&normalized) {
				output.push_str("[redacted]");
			} else {
				output.push_str(word);
			}
			credential = scheme;
		}
		output.push_str(&part[word.len()..]);
	}
	output
}

fn inline_auth_credential(value: &str) -> bool {
	let value = value
		.trim_matches(|character: char| matches!(character, '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}'))
		.trim()
		.to_ascii_lowercase();
	for scheme in ["bearer", "basic"] {
		for (index, _) in value.match_indices(scheme) {
			if value[..index]
				.chars()
				.next_back()
				.is_some_and(|character| character.is_ascii_alphanumeric())
			{
				continue;
			}
			let rest = &value[index + scheme.len()..];
			// Stop at the next letter even when the word contains many
			// markers. Each punctuation run belongs to at most one match.
			if rest
				.chars()
				.find(|c| !c.is_ascii_punctuation())
				.is_some_and(char::is_whitespace)
			{
				return true;
			}
		}
	}
	false
}

fn auth_scheme(value: &str) -> bool {
	let value = value
		.trim_matches(|character: char| matches!(character, '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}'))
		.trim()
		.to_ascii_lowercase();
	for scheme in ["bearer", "basic"] {
		for (index, _) in value.match_indices(scheme) {
			if value[..index]
				.chars()
				.next_back()
				.is_some_and(|character| character.is_ascii_alphanumeric())
			{
				continue;
			}
			let rest = &value[index + scheme.len()..];
			if rest
				.chars()
				.all(|character| character.is_ascii_punctuation() || character.is_ascii_whitespace())
			{
				return true;
			}
		}
	}
	false
}

fn url_userinfo(value: &str) -> bool {
	let lower = value.to_ascii_lowercase();
	let mut start = 0;
	while let Some(offset) = lower[start..].find("://") {
		let scheme_end = start + offset;
		let authority_start = scheme_end + 3;
		let authority = &value[authority_start..];
		let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
		if authority.contains('@') {
			return true;
		}
		start = authority_start;
	}
	false
}

// Fold escapes as they complete, including an escaped '%' in a nested URL.
// Each reduction consumes two bytes, keeping the scan linear.
fn decode_marker(word: &str) -> String {
	let mut decoded = Vec::with_capacity(word.len());
	for byte in word.bytes() {
		decoded.push(byte);
		while let [.., b'%', high, low] = decoded.as_slice()
			&& let (Some(high), Some(low)) = (char::from(*high).to_digit(16), char::from(*low).to_digit(16))
		{
			decoded.truncate(decoded.len() - 3);
			decoded.push((high * 16 + low) as u8);
		}
	}
	decoded.make_ascii_lowercase();
	String::from_utf8_lossy(&decoded).into_owned()
}

fn validate_cors_origin(origin: Option<&str>) -> anyhow::Result<()> {
	let Some(origin) = origin else { return Ok(()) };
	let parsed = origin.parse::<url::Url>().context("invalid --cors-origin")?;
	anyhow::ensure!(
		matches!(parsed.scheme(), "http" | "https")
			&& parsed.host().is_some()
			&& parsed.username().is_empty()
			&& parsed.password().is_none()
			&& parsed.query().is_none()
			&& parsed.fragment().is_none()
			&& (parsed.path().is_empty() || parsed.path() == "/"),
		"--cors-origin must be an http:// or https:// origin"
	);
	Ok(())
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
				},
			}),
		}
	}
}

/// Like [`Input`], but accepts an empty body as the type's default value.
/// Non-empty requests go through the same JSON extractor and error envelope.
struct OptionalInput<T>(T);

impl<T> FromRequest<ServerState> for OptionalInput<T>
where
	T: serde::de::DeserializeOwned + Default,
{
	type Rejection = ApiError;

	async fn from_request(request: Request<Body>, state: &ServerState) -> Result<Self, ApiError> {
		let (parts, body) = request.into_parts();
		let bytes = axum::body::to_bytes(body, MAX_BODY_BYTES).await.map_err(|error| {
			let status =
				std::error::Error::source(&error).is_some_and(|source| source.is::<http_body_util::LengthLimitError>());
			if status {
				ApiError {
					status: StatusCode::PAYLOAD_TOO_LARGE,
					body: ApiErrorBody {
						code: "invalid_input",
						message: "the control request is invalid",
					},
				}
			} else {
				ApiError::bad_request("invalid control request")
			}
		})?;
		if bytes.is_empty() {
			return Ok(Self(T::default()));
		}
		Input::<T>::from_request(Request::from_parts(parts, Body::from(bytes)), state)
			.await
			.map(|Input(value)| Self(value))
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceCondition {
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
	OptionalInput(input): OptionalInput<DuplicateInput>,
) -> Result<Json<ApiState>, ApiError> {
	let id = scene_id(&id)?;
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
	ControlQuery(condition): ControlQuery<SourceCondition>,
	Input(source): Input<Source>,
) -> Result<Json<ApiState>, ApiError> {
	let gesture = condition.gesture;
	edit(
		state,
		Condition {
			expected_revision: condition.expected_revision,
		},
		Mutation::PutSource(name, source, gesture),
	)
	.await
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
		crate::engine::CommandResult::Snapshot(snapshot) | crate::engine::CommandResult::Label(_, snapshot) => {
			Ok(snapshot)
		}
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

fn safe_web_path(requested: &str) -> Option<&str> {
	let path = requested.trim_start_matches('/');
	let lowered = path.to_ascii_lowercase();
	if path
		.split('/')
		.any(|part| part == ".." || part.is_empty() && !path.is_empty())
		|| path.contains('\\')
		|| lowered.contains("%2e")
		|| lowered.contains("%2f")
		|| lowered.contains("%5c")
	{
		None
	} else {
		Some(path)
	}
}

fn web_mime(path: &str) -> &'static str {
	match FsPath::new(path).extension().and_then(|ext| ext.to_str()) {
		Some("html") => "text/html; charset=utf-8",
		Some("js" | "mjs") => "text/javascript",
		Some("css") => "text/css",
		Some("json" | "map") => "application/json",
		Some("svg") => "image/svg+xml",
		Some("wasm") => "application/wasm",
		Some("png") => "image/png",
		Some("jpg" | "jpeg") => "image/jpeg",
		Some("webp") => "image/webp",
		Some("ico") => "image/x-icon",
		Some("woff2") => "font/woff2",
		_ => "application/octet-stream",
	}
}

async fn web_file(state: &ServerState, requested: &str) -> Response {
	let Some(root) = state.config.web_dir.as_deref() else {
		return StatusCode::NOT_FOUND.into_response();
	};
	let Some(path) = safe_web_path(requested) else {
		return StatusCode::NOT_FOUND.into_response();
	};
	let file = match tokio::fs::canonicalize(root.join(path)).await {
		Ok(file) => file,
		Err(_) => return StatusCode::NOT_FOUND.into_response(),
	};
	if !file.starts_with(root)
		|| !tokio::fs::metadata(&file)
			.await
			.is_ok_and(|metadata| metadata.is_file())
	{
		return StatusCode::NOT_FOUND.into_response();
	}
	let metadata = match tokio::fs::metadata(&file).await {
		Ok(metadata) if metadata.len() <= MAX_WEB_FILE_BYTES => metadata,
		Ok(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
		Err(_) => return StatusCode::NOT_FOUND.into_response(),
	};
	let handle = match tokio::fs::File::open(file).await {
		Ok(handle) => handle,
		Err(_) => return StatusCode::NOT_FOUND.into_response(),
	};
	let mut bytes = Vec::with_capacity(metadata.len() as usize);
	let mut handle = handle.take(MAX_WEB_FILE_BYTES.saturating_add(1));
	if handle.read_to_end(&mut bytes).await.is_err() {
		return StatusCode::NOT_FOUND.into_response();
	}
	if bytes.len() as u64 > MAX_WEB_FILE_BYTES {
		return StatusCode::PAYLOAD_TOO_LARGE.into_response();
	}
	{
		let mime = web_mime(path);
		(
			[
				(header::CONTENT_TYPE, mime),
				(header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
			],
			bytes,
		)
			.into_response()
	}
}

#[derive(Clone, Debug, Serialize)]
struct ApiErrorBody {
	code: &'static str,
	message: &'static str,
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
			},
		}
	}
	fn unavailable() -> Self {
		Self {
			status: StatusCode::SERVICE_UNAVAILABLE,
			body: ApiErrorBody {
				code: "unavailable",
				message: "the mixer is at its connection limit",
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
			Some(Rejected::StreamActive) => Self::conflict_message("stop the stream before changing the canvas"),
			None => Self::domain(error),
		}
	}
	fn guest(error: anyhow::Error) -> Self {
		match error.downcast_ref::<crate::guests::GuestError>() {
			Some(crate::guests::GuestError::Missing) => Self::not_found_message("the requested guest was not found"),
			None if error.chain().any(|cause| {
				cause.downcast_ref::<std::io::Error>().is_some()
					|| cause.downcast_ref::<crate::engine::ProgramStopped>().is_some()
			}) =>
			{
				Self::internal("the guest operation failed")
			}
			None => Self::bad_request_message("the guest request is invalid"),
		}
	}
	fn destination(error: anyhow::Error) -> Self {
		if let Some(error) = error.downcast_ref::<crate::destinations::DestinationError>() {
			return match error {
				crate::destinations::DestinationError::Missing => {
					Self::not_found_message("the requested destination was not found")
				}
				crate::destinations::DestinationError::External => {
					Self::internal("destination settings could not be saved")
				}
			};
		}
		if error
			.chain()
			.any(|cause| cause.downcast_ref::<std::io::Error>().is_some())
		{
			return Self::internal("destination settings could not be saved");
		}
		Self::bad_request_message("the destination settings are invalid")
	}
	fn domain(error: anyhow::Error) -> Self {
		if let Some(error) = error.downcast_ref::<moq_scene::Error>() {
			return match error {
				moq_scene::Error::Conflict(_) => Self::conflict(),
				moq_scene::Error::Invalid(_) => Self::bad_request_message("the scene edit is invalid"),
				_ => Self::internal("scene operation failed"),
			};
		}
		Self::internal("control operation failed")
	}
	fn recording(error: anyhow::Error) -> Self {
		if error
			.downcast_ref::<crate::record::RecordingError>()
			.is_some_and(|error| matches!(error, crate::record::RecordingError::AlreadyActive))
		{
			return Self::conflict_message("recording is already active");
		}
		Self::internal("recording could not be changed")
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
			},
		}
	}
	fn internal(_: &'static str) -> Self {
		Self {
			status: StatusCode::INTERNAL_SERVER_ERROR,
			body: ApiErrorBody {
				code: "internal",
				message: "the mixer could not complete the request",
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
mod preview_tests {
	use super::*;

	#[test]
	fn preview_subprotocol_requires_a_supported_offer() {
		let mut headers = HeaderMap::new();
		headers.insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("bogus"));
		assert_eq!(
			negotiate_subprotocol(&headers, &moq_net::Versions::default()),
			Err(StatusCode::BAD_REQUEST)
		);
		let protocol = supported_subprotocols(&moq_net::Versions::default()).remove(0);
		headers.insert(
			header::SEC_WEBSOCKET_PROTOCOL,
			HeaderValue::from_str(&protocol).unwrap(),
		);
		assert_eq!(
			negotiate_subprotocol(&headers, &moq_net::Versions::default()),
			Ok(protocol)
		);
	}
}
