//! Headless MoQ Studio mixer.

pub mod api;
mod autosave;
mod destinations;
mod engine;
mod feed;
mod guests;
mod ladder;
mod mix;
mod record;
mod recording_name;
mod retry;
mod sharing;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
	let _ = tracing_subscriber::fmt().with_target(false).try_init();
	let mut args = Args::parse(std::env::args_os().skip(1))?;
	if args.help {
		Args::print_help();
		return Ok(());
	}
	let mut config = args.api;
	let collection = match args.scene.as_deref() {
		Some(path) => {
			let text = tokio::fs::read_to_string(path).await?;
			moq_scene::Collection::from_toml(&text)?
		}
		None => moq_scene::Collection::new(),
	};
	if config.api_token.is_none() {
		config.api_token = std::env::var_os("MOQ_STUDIO_TOKEN")
			.map(|value| {
				value
					.into_string()
					.map_err(|_| anyhow::anyhow!("MOQ_STUDIO_TOKEN must be ASCII"))
			})
			.transpose()?;
	}
	config.resolve_token()?;
	if let (Some(relay), Some(preview)) = (&args.relay, &args.preview_relay) {
		anyhow::ensure!(
			relay_target(relay) != relay_target(preview),
			"--preview-relay must use a different relay path from --relay"
		);
	}
	let destinations = args.destinations.unwrap_or_else(|| {
		destinations::default_path(args.scene.as_deref().unwrap_or(std::path::Path::new("show.toml")))
	});
	destinations::check_private(&destinations, config.web_dir.as_deref())?;
	if let Some(tls_key) = &config.tls_key {
		destinations::check_private(tls_key, config.web_dir.as_deref())?;
	}
	moq_tokio::crypto::install_default();
	args.guests
		.prepare(args.relay.as_ref(), args.scene.as_deref(), config.web_dir.as_deref())?;
	let joining = guests::Joining::connect(
		&args.guests,
		args.relay.as_ref(),
		&Default::default(),
		Default::default(),
	)?;
	let gpu = engine::Gpu::new().await?;
	let mut launch = engine::Launch::new(gpu, collection);
	launch.scene_path = args.scene;
	launch.destinations = Some(destinations);
	launch.media_dir = args.media_dir;
	launch.media_excluded = private_media_paths(
		launch.scene_path.as_deref(),
		launch.destinations.as_deref(),
		args.guests.room_key.as_deref(),
		config.tls_key.as_deref(),
	);
	launch.recordings = args.recordings;
	if args.allow_private_destinations {
		launch.destination_policy = kuic_sock::DialPolicy::any();
	}
	launch.guests = joining;
	let mut source_relay = None;
	if let Some(url) = args.relay {
		let client = moq_tokio::connect::Config::default().init(Default::default())?;
		let origin = moq_tokio::origin::spawn();
		launch.origin = Some(origin.consume());
		// In the background, so an unreachable relay never holds up the control API.
		source_relay = Some(tokio::spawn(follow_sources(
			client.clone().with_subscriber(origin),
			url.clone(),
		)));
		launch.relay = Some(engine::Relay { client, url });
	}
	if let Some(url) = args.preview_relay {
		let client = moq_tokio::connect::Config::default().init(Default::default())?;
		config.preview_relay = Some(engine::Relay { client, url });
	}
	let engine = engine::Engine::start(launch).await?;
	let result = api::serve(engine.clone(), config).await;
	let _ = engine.shutdown().await;
	if let Some(source_relay) = source_relay {
		source_relay.abort();
	}
	result
}

/// Keep `client`, which subscribes to the scene's remote sources, connected to the relay at `url`.
///
/// An established connection redials by itself, but a failed first dial ends it.
async fn follow_sources(client: moq_tokio::Client, url: url::Url) {
	let mut retry = retry::Retry::default();
	loop {
		let started = kio::clock::now();
		let error = match client.connect(url.clone()).await {
			Ok(connection) => match connection.closed().await {
				Ok(()) => "closed by the relay".to_owned(),
				Err(error) => error.to_string(),
			},
			Err(error) => error.to_string(),
		};
		tracing::warn!(error = %api::redact_text(&error), "source relay is unavailable, retrying");
		retry.wait(started).await;
	}
}

fn relay_target(url: &url::Url) -> url::Url {
	let mut target = url.clone();
	let _ = target.set_username("");
	let _ = target.set_password(None);
	target.set_query(None);
	target
}

#[derive(usage_rs::Cli, Debug)]
#[usage(
	name = "moq-studio",
	disable_help_flag,
	unknown_flags = "error",
	args_override_self = false
)]
struct ParsedArgs {
	#[usage(long)]
	listen: Option<std::net::SocketAddr>,
	#[usage(long)]
	api_token: Option<String>,
	#[usage(long)]
	preview_token: Option<String>,
	#[usage(long)]
	tls_cert: Option<std::path::PathBuf>,
	#[usage(long)]
	tls_key: Option<std::path::PathBuf>,
	#[usage(long)]
	allow_insecure_http: bool,
	#[usage(long)]
	allow_private_destinations: bool,
	#[usage(long)]
	cors_origin: Option<String>,
	#[usage(long)]
	web_dir: Option<std::path::PathBuf>,
	#[usage(long)]
	media_dir: Option<std::path::PathBuf>,
	#[usage(flatten)]
	guests: guests::Config,
	#[usage(long = "relay")]
	relay: Option<url::Url>,
	#[usage(long = "preview-relay")]
	preview_relay: Option<url::Url>,
	#[usage(long)]
	destinations: Option<std::path::PathBuf>,
	#[usage(long)]
	recordings: Option<std::path::PathBuf>,
	#[usage(long = "scene")]
	scene_flag: Option<std::path::PathBuf>,
	scene: Option<std::path::PathBuf>,
	#[usage(short = 'h', long)]
	help: bool,
}

struct Args {
	api: api::ApiConfig,
	guests: guests::Config,
	scene: Option<std::path::PathBuf>,
	media_dir: Option<std::path::PathBuf>,
	destinations: Option<std::path::PathBuf>,
	recordings: std::path::PathBuf,
	allow_private_destinations: bool,
	relay: Option<url::Url>,
	preview_relay: Option<url::Url>,
	help: bool,
}

impl Args {
	fn parse(values: impl Iterator<Item = std::ffi::OsString>) -> anyhow::Result<Self> {
		let values: Vec<_> = values.collect();
		let argv: Vec<_> = values.iter().map(std::ffi::OsString::as_os_str).collect();
		let parsed = ParsedArgs::parse_from(&argv).map_err(|err| {
			let answer = moq_tokio::cli::answer(ParsedArgs::spec(), ParsedArgs::command(), &argv, err);
			anyhow::anyhow!("{}", answer.message())
		})?;
		anyhow::ensure!(
			parsed.scene_flag.is_none() || parsed.scene.is_none(),
			"--scene cannot be used with a positional scene"
		);
		let mut api = api::ApiConfig::default();
		api.listen = parsed.listen.unwrap_or(api.listen);
		api.api_token = parsed.api_token;
		api.preview_token = parsed.preview_token;
		api.tls_cert = parsed.tls_cert;
		api.tls_key = parsed.tls_key;
		api.allow_insecure_http = parsed.allow_insecure_http;
		api.cors_origin = parsed.cors_origin;
		api.web_dir = parsed.web_dir;
		Ok(Self {
			api,
			guests: parsed.guests,
			scene: parsed.scene_flag.or(parsed.scene),
			media_dir: parsed.media_dir,
			destinations: parsed.destinations,
			recordings: parsed.recordings.unwrap_or_else(|| "recordings".into()),
			allow_private_destinations: parsed.allow_private_destinations,
			relay: parsed.relay,
			preview_relay: parsed.preview_relay,
			help: parsed.help,
		})
	}

	fn print_help() {
		println!(
			"moq-studio [OPTIONS] [SCENE]\n\nOptions:\n  --listen ADDR\n  --api-token TOKEN (or MOQ_STUDIO_TOKEN)\n  --preview-token TOKEN\n  --relay URL\n  --room PATH [--room-key FILE]\n  --join-page URL (default https://join.studio.moq.dev/)\n  --guest-expiry DURATION (default 4h, minimum 1m)\n  --preview-relay URL\n  --tls-cert PEM --tls-key PEM\n  --allow-insecure-http\n  --allow-private-destinations\n  --cors-origin ORIGIN\n  --web-dir DIR\n  --media-dir DIR\n  --scene FILE\n  --destinations FILE\n  --recordings DIR\n  -h, --help"
		);
	}
}

fn private_media_paths(
	scene: Option<&std::path::Path>,
	destinations: Option<&std::path::Path>,
	room_key: Option<&std::path::Path>,
	tls_key: Option<&std::path::Path>,
) -> Vec<std::path::PathBuf> {
	let mut paths = [destinations, room_key, tls_key]
		.into_iter()
		.flatten()
		.map(absolute_path)
		.collect::<Vec<_>>();
	if let Some(room_key) = room_key {
		paths.push(absolute_path(&room_key.with_extension("guests.toml")));
	}
	let dir = scene
		.and_then(|scene| scene.parent())
		.filter(|parent| !parent.as_os_str().is_empty())
		.unwrap_or(std::path::Path::new("."));
	let state_dir = dir.join(".moq-studio");
	paths.push(absolute_path(&state_dir));
	if let Some(scene) = scene.and_then(std::path::Path::file_name) {
		paths.push(absolute_path(&state_dir.join(scene)));
	}
	paths
}

fn absolute_path(path: &std::path::Path) -> std::path::PathBuf {
	if path.is_absolute() {
		return path.to_path_buf();
	}
	std::env::current_dir()
		.map(|cwd| cwd.join(path))
		.unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod test;
