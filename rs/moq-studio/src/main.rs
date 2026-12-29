//! Headless MoQ Studio mixer.

#![expect(dead_code, reason = "headless mixer services are mounted by sibling quests")]

pub mod api;
mod autosave;
mod destinations;
mod engine;
mod feed;
mod guests;
mod health;
mod ladder;
mod mix;
mod probe;
mod record;
mod recording_name;
mod retry;
mod sharing;
mod uplink;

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
		config.api_token = std::env::var("MOQ_STUDIO_TOKEN").ok();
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

struct Args {
	api: api::ApiConfig,
	guests: guests::Config,
	scene: Option<std::path::PathBuf>,
	destinations: Option<std::path::PathBuf>,
	recordings: std::path::PathBuf,
	allow_private_destinations: bool,
	relay: Option<url::Url>,
	preview_relay: Option<url::Url>,
	help: bool,
}

impl Args {
	fn parse(values: impl Iterator<Item = std::ffi::OsString>) -> anyhow::Result<Self> {
		let mut args = Self {
			api: api::ApiConfig::default(),
			guests: Default::default(),
			scene: None,
			destinations: None,
			recordings: "recordings".into(),
			allow_private_destinations: false,
			relay: None,
			preview_relay: None,
			help: false,
		};
		let mut values = values.peekable();
		while let Some(value) = values.next() {
			let value = value.to_string_lossy();
			match value.as_ref() {
				"--help" | "-h" => args.help = true,
				"--listen" => args.api.listen = Self::next_value(&mut values, "--listen")?.parse()?,
				"--api-token" => args.api.api_token = Some(Self::next_value(&mut values, "--api-token")?),
				"--preview-token" => args.api.preview_token = Some(Self::next_value(&mut values, "--preview-token")?),
				"--tls-cert" => args.api.tls_cert = Some(Self::next_value(&mut values, "--tls-cert")?.into()),
				"--tls-key" => args.api.tls_key = Some(Self::next_value(&mut values, "--tls-key")?.into()),
				"--allow-insecure-http" => args.api.allow_insecure_http = true,
				"--allow-private-destinations" => args.allow_private_destinations = true,
				"--cors-origin" => args.api.cors_origin = Some(Self::next_value(&mut values, "--cors-origin")?),
				"--web-dir" => args.api.web_dir = Some(Self::next_value(&mut values, "--web-dir")?.into()),
				"--room" => args.guests.room = Some(Self::next_value(&mut values, "--room")?),
				"--room-key" => args.guests.room_key = Some(Self::next_value(&mut values, "--room-key")?.into()),
				"--join-page" => args.guests.join_page = Some(Self::next_value(&mut values, "--join-page")?.parse()?),
				"--guest-expiry" => {
					args.guests.guest_expiry = Some(Self::next_value(&mut values, "--guest-expiry")?.parse()?)
				}
				"--relay" => args.relay = Some(Self::next_value(&mut values, "--relay")?.parse()?),
				"--preview-relay" => {
					args.preview_relay = Some(Self::next_value(&mut values, "--preview-relay")?.parse()?)
				}
				"--destinations" => args.destinations = Some(Self::next_value(&mut values, "--destinations")?.into()),
				"--recordings" => args.recordings = Self::next_value(&mut values, "--recordings")?.into(),
				"--scene" => args.scene = Some(Self::next_value(&mut values, "--scene")?.into()),
				flag if flag.starts_with('-') => anyhow::bail!("unknown flag {flag}"),
				path if args.scene.is_none() => args.scene = Some(path.into()),
				path => anyhow::bail!("unexpected argument {path}"),
			}
		}
		Ok(args)
	}

	fn next_value<I: Iterator<Item = std::ffi::OsString>>(
		values: &mut std::iter::Peekable<I>,
		flag: &str,
	) -> anyhow::Result<String> {
		values
			.next()
			.map(|value| value.to_string_lossy().into_owned())
			.ok_or_else(|| anyhow::anyhow!("{flag} requires a value"))
	}

	fn print_help() {
		println!(
			"moq-studio [OPTIONS] [SCENE]\n\nOptions:\n  --listen ADDR\n  --api-token TOKEN (or MOQ_STUDIO_TOKEN)\n  --preview-token TOKEN\n  --relay URL\n  --room PATH [--room-key FILE]\n  --join-page URL (default https://join.studio.moq.dev/)\n  --guest-expiry DURATION (default 4h, minimum 1m)\n  --preview-relay URL\n  --tls-cert PEM --tls-key PEM\n  --allow-insecure-http\n  --allow-private-destinations\n  --cors-origin ORIGIN\n  --web-dir DIR\n  --scene FILE\n  --destinations FILE\n  --recordings DIR\n  -h, --help"
		);
	}
}

#[cfg(test)]
mod test;
