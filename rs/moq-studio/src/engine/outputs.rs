//! Fan out on a private sibling of 'program'. Its Opus rendition references
//! the program track. Only an explicit AAC request needs another audio encoder.
use std::collections::HashMap;

use kuic_sock::DialPolicy;
use moq_egress::{Destination, Dialer, Egress, Endpoint, State, Target};
use moq_mux::select;

use super::program::{Program, ProgramEvent};
use super::render::VideoRung;
use super::*;
use crate::destinations::{self, Protocol, Saved};
use crate::sharing::{AudioCodec, Codec, Encode, Sharing};

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Status {
	id: destinations::Id,
	name: String,
	kind: Protocol,
	/// WHIP addresses are credentials, including their paths.
	#[serde(skip_serializing_if = "Option::is_none")]
	url: Option<url::Url>,
	enabled: bool,
	audio: AudioCodec,
	encode: Encode,
	state: &'static str,
	error: Option<String>,
}

pub(super) struct Outputs {
	pub store: destinations::Store,
	pub saving: bool,
	destination_policy: DialPolicy,
	live: Option<Live>,
	/// Setup errors common to the private broadcast only.
	error: Option<String>,
	last_errors: HashMap<destinations::Id, String>,
	last_setup_errors: HashMap<destinations::Id, String>,
	/// Failed pushes are retried only after Go Live or an edit to that push.
	retry_all: bool,
	retry_ids: std::collections::HashSet<String>,
	blocked: std::collections::HashSet<String>,
}

struct Live {
	pushes: HashMap<destinations::Id, Push>,
	video: Sharing<Encode, Video>,
	aac: audio::Track,
	egress: Egress,
	route: moq_net::origin::Route,
	catalog: moq_mux::catalog::Producer,
	openers: tokio::task::JoinSet<()>,
	retiring: tokio::task::JoinSet<()>,
}

struct RetryPolicy<'a> {
	all: bool,
	ids: &'a std::collections::HashSet<String>,
	blocked: &'a std::collections::HashSet<String>,
}

struct Push {
	endpoint: Endpoint,
	encode: Encode,
	audio: AudioCodec,
	destination: Destination,
}

struct Video {
	track: String,
	opening: Option<oneshot::Receiver<anyhow::Result<VideoOutput>>>,
	output: Option<VideoOutput>,
	error: Option<String>,
	/// Fractional frames due at the requested rate, in canvas ticks.
	phase: u32,
}

impl Outputs {
	pub fn new(path: PathBuf, destination_policy: DialPolicy) -> anyhow::Result<Self> {
		Ok(Self {
			store: destinations::Store::load(path)?,
			saving: false,
			destination_policy,
			live: None,
			error: None,
			last_errors: HashMap::new(),
			last_setup_errors: HashMap::new(),
			retry_all: false,
			retry_ids: std::collections::HashSet::new(),
			blocked: std::collections::HashSet::new(),
		})
	}

	pub fn stop(&mut self) {
		let errors: Vec<_> = self
			.live
			.as_ref()
			.into_iter()
			.flat_map(|live| live.pushes.keys().filter_map(|id| live.status_error(id)))
			.collect();
		for (id, error) in errors {
			self.last_errors.insert(id, error);
		}
		if let Some(error) = self.error.take() {
			for saved in self.store.settings().filter(|saved| saved.on) {
				self.last_setup_errors.insert(saved.id.clone(), error.clone());
			}
		}
		// Egress remembers which endpoints took media, so an immediate
		// restart can redial a server still holding our previous session.
		if let Some(live) = &mut self.live {
			live.pushes.clear();
			for mut video in live.video.take() {
				video.retire_output(&mut live.retiring);
			}
			live.aac.clear();
			live.openers.abort_all();
		}
	}

	pub fn clear_errors(&mut self) {
		self.last_errors.clear();
		self.last_setup_errors.clear();
		self.error = None;
		self.retry_all = true;
		self.blocked.clear();
	}

	pub fn replace_store(&mut self, store: destinations::Store, affected: Option<String>) {
		let ids: std::collections::HashSet<_> = store.settings().map(|saved| saved.id.clone()).collect();
		self.last_errors
			.retain(|id, _| ids.contains(id) && affected.as_deref() != Some(id.as_str()));
		self.last_setup_errors
			.retain(|id, _| ids.contains(id) && affected.as_deref() != Some(id.as_str()));
		if let Some(id) = affected {
			self.retry_ids.insert(id.clone());
			self.blocked.remove(&id);
		}
		self.store = store;
		self.error = None;
	}

	pub fn configured(&self) -> bool {
		self.store.settings().any(|saved| saved.on)
	}

	pub fn live(&self) -> bool {
		self.live.as_ref().is_some_and(|live| {
			live.pushes.values().any(|push| {
				matches!(push.destination.state(), State::Live)
					&& live.video.get(&push.encode).is_none_or(|video| video.error.is_none())
					&& (push.audio != AudioCodec::Aac || live.aac.available())
			})
		})
	}

	pub async fn drained(&mut self) {
		if let Some(live) = &mut self.live {
			live.openers.abort_all();
			while live.openers.join_next().await.is_some() {}
			live.egress.drained().await;
			while live.retiring.join_next().await.is_some() {}
		}
	}

	pub fn prune_failed(&mut self) {
		let Some(live) = &mut self.live else { return };
		let failed_audio = live.aac.error().is_some();
		let failed: Vec<_> = live
			.pushes
			.iter()
			.filter(|(_, push)| {
				push.destination.state().is_final()
					|| live.video.get(&push.encode).is_some_and(|video| video.error.is_some())
					|| (push.audio == AudioCodec::Aac && failed_audio)
			})
			.map(|(id, _)| id.clone())
			.collect();
		for id in failed {
			let error = live.pushes.get(&id).and_then(|push| live.status_for_push(push).1);
			if let Some(push) = live.pushes.remove(&id) {
				self.blocked.insert(id.as_str().to_owned());
				if let Some(error) = error {
					self.last_errors.insert(id.clone(), error);
				}
				if let Some(mut video) = live.video.leave(&push.encode) {
					video.retire_output(&mut live.retiring);
				}
				drop(push.destination);
			}
		}
	}

	pub fn retiring(&self) -> usize {
		self.live.as_ref().map_or(0, |live| live.retiring.len())
	}

	pub fn reap_retiring(&mut self) {
		if let Some(live) = &mut self.live {
			while live.retiring.try_join_next().is_some() {}
		}
	}

	pub fn sending(&self) -> bool {
		self.live.as_ref().is_some_and(|live| {
			live.pushes.values().any(|push| {
				!push.destination.state().is_final()
					&& live.video.get(&push.encode).is_none_or(|video| video.error.is_none())
					&& (push.audio != AudioCodec::Aac || live.aac.available())
			})
		})
	}

	#[cfg(test)]
	pub fn tracks(&self) -> usize {
		self.live
			.as_ref()
			.map_or(0, |live| live.catalog.snapshot().video.renditions.len())
	}

	pub fn snapshot(&self) -> Vec<Status> {
		self.store
			.settings()
			.map(|saved| {
				let kind = saved.protocol().expect("validated");
				let (state, error) = if !saved.on {
					("disabled", None)
				} else if let Some(error) = self.error.as_ref().or_else(|| self.last_setup_errors.get(&saved.id)) {
					("failed", Some(error.clone()))
				} else if let Some(live) = &self.live {
					let current = live.status(saved);
					if current.1.is_some() || current.0 != "off" {
						current
					} else {
						self.last_errors
							.get(&saved.id)
							.map_or(("off", None), |error| ("failed", Some(error.clone())))
					}
				} else {
					self.last_errors
						.get(&saved.id)
						.map_or(("off", None), |error| ("failed", Some(error.clone())))
				};
				Status {
					id: saved.id.clone(),
					name: saved.name.clone(),
					kind,
					url: (kind == Protocol::Rtmp).then(|| saved.url.clone()),
					enabled: saved.on,
					audio: saved.audio,
					encode: saved.encode,
					state,
					error,
				}
			})
			.collect()
	}

	pub fn workers(&mut self) -> impl Iterator<Item = &VideoOutput> {
		self.live
			.iter_mut()
			.flat_map(|live| live.video.iter_mut())
			.filter_map(|(_, video)| video.output.as_ref())
	}

	pub fn worker_count(&mut self) -> usize {
		self.workers().count()
	}

	pub fn frame(&mut self, tick: &mut export::Tick, fps: u32) {
		if let Some(live) = &mut self.live {
			for (encode, video) in live.video.iter_mut() {
				video.frame(tick, encode.framerate, fps);
			}
			for (_, video) in live.video.iter_mut() {
				if video.error.is_some() {
					video.retire_output(&mut live.retiring);
				}
			}
		}
	}
}

impl Program {
	/// Serialize control commands until the write commits, while continuing
	/// to service the render clock, audio and relay events during fsync.
	pub(super) fn save_destinations(
		&mut self,
		change: destinations::Change,
		reply: oneshot::Sender<anyhow::Result<CommandResult>>,
	) {
		self.handles.outputs.saving = true;
		let store = self.handles.outputs.store.clone();
		let events = self.event_sender.clone();
		let affected = match &change {
			destinations::Change::Update(id, _) | destinations::Change::Remove(id) => Some(id.clone()),
			destinations::Change::Add(_) => None,
		};
		tokio::spawn(async move {
			let result = tokio::task::spawn_blocking(move || store.changed(change))
				.await
				.map_err(anyhow::Error::from)
				.and_then(|result| result);
			let _ = events.send(ProgramEvent::SavedDestinations {
				result,
				reply,
				affected,
			});
		});
	}

	pub(super) fn sync_outputs(&mut self) {
		if !self.handles.outputs.store.settings().any(|saved| saved.on) {
			self.handles.outputs.stop();
			return;
		}
		let live = match &mut self.handles.outputs.live {
			Some(live) => live,
			None => match Live::new(
				&self.handles._local_origin,
				&self.handles._catalog,
				self.handles.outputs.destination_policy.clone(),
				self.handles.audio.aac.clone(),
			) {
				Ok(live) => {
					self.handles.outputs.error = None;
					self.handles.outputs.last_setup_errors.clear();
					self.handles.outputs.live.insert(live)
				}
				Err(error) => {
					self.handles.outputs.error = Some(format!("cannot start destinations: {error}"));
					if let Some(error) = &self.handles.outputs.error {
						for saved in self.handles.outputs.store.settings().filter(|saved| saved.on) {
							self.handles
								.outputs
								.last_setup_errors
								.insert(saved.id.clone(), error.clone());
						}
					}
					return;
				}
			},
		};
		let bus = self.render.sources.context().audio.config();
		let input = moq_audio::encode::Input::new(bus.sample_rate, bus.layout);
		live.reconcile(
			&self.handles.outputs.store,
			&self.render.gpu,
			&self.render.export.scalers,
			self.doc.collection.canvas(),
			input,
			RetryPolicy {
				all: self.handles.outputs.retry_all,
				ids: &self.handles.outputs.retry_ids,
				blocked: &self.handles.outputs.blocked,
			},
		);
		self.handles.outputs.retry_all = false;
		self.handles.outputs.retry_ids.clear();
	}
}

impl Live {
	fn status_error(&self, id: &destinations::Id) -> Option<(destinations::Id, String)> {
		let saved = self.pushes.get(id)?;
		let (_, error) = self.status_for_push(saved);
		error.map(|error| (id.clone(), error))
	}

	fn status_for_push(&self, push: &Push) -> (&'static str, Option<String>) {
		if push.audio == AudioCodec::Aac
			&& let Some(error) = self.aac.error()
		{
			return ("failed", Some(format!("AAC encoder: {error}")));
		}
		if let Some(error) = self.video.get(&push.encode).and_then(|video| video.error.as_ref()) {
			return ("failed", Some(error.clone()));
		}
		match push.destination.state() {
			State::Live => ("live", None),
			State::Retrying { .. } => ("retrying", Some("connection lost".into())),
			State::Failed {
				kind: moq_egress::FailureKind::Policy,
				..
			} => (
				"failed",
				Some("destination refused by dial policy; use --allow-private-destinations".into()),
			),
			State::Failed {
				kind: moq_egress::FailureKind::Unsupported,
				..
			} => (
				"failed",
				Some("destination does not support the selected codec or renditions".into()),
			),
			State::Failed { .. } | State::Ended => ("failed", Some("destination did not accept the stream".into())),
			_ => ("connecting", None),
		}
	}
	fn new(
		origin: &moq_net::origin::Producer,
		program: &moq_mux::catalog::Producer,
		policy: DialPolicy,
		aac: audio::Track,
	) -> anyhow::Result<Self> {
		let route = origin.route("destinations", moq_net::origin::RouteOptions::hidden())?;
		let mut broadcast = route.broadcast().clone();
		let mut initial = hang::Catalog::default();
		let mut opus = program
			.snapshot()
			.audio
			.renditions
			.remove("audio")
			.context("program audio unavailable")?;
		opus.broadcast = Some(moq_net::path::Relative::new("program")?);
		initial.audio.renditions.insert("audio".into(), opus);
		let config = moq_mux::catalog::Config::default()
			.with_catalog(initial)
			.with_clock(program.clock());
		let catalog = moq_mux::catalog::Producer::new(&mut broadcast, config)?;
		route.announce()?;
		let mut config = moq_egress::Config::default();
		config.policy = policy;
		let egress = Egress::new(&Dialer::new(config)?, origin.consume(), broadcast.consume())?;
		Ok(Self {
			pushes: HashMap::new(),
			video: Sharing::default(),
			aac,
			egress,
			route,
			catalog,
			openers: tokio::task::JoinSet::new(),
			retiring: tokio::task::JoinSet::new(),
		})
	}

	/// Join replacements before leaving old encoders. In particular, changing a
	/// key or switching the audio codec never reopens an unchanged video.
	fn reconcile(
		&mut self,
		store: &destinations::Store,
		gpu: &Gpu,
		scalers: &export::Scalers,
		canvas: moq_scene::Canvas,
		input: moq_audio::encode::Input,
		retry: RetryPolicy<'_>,
	) {
		while let Some(result) = self.openers.try_join_next() {
			if let Err(error) = result {
				tracing::warn!(%error, "destination video opener stopped");
			}
		}
		let mut before = std::mem::take(&mut self.pushes);
		let mut retry_failed_encodes: std::collections::HashSet<_> = before
			.iter()
			.filter(|(id, push)| {
				(retry.all || retry.ids.contains(id.as_str()))
					&& self.video.get(&push.encode).is_some_and(|video| video.error.is_some())
			})
			.map(|(_, push)| push.encode)
			.collect();
		// A newly added destination must not join an encoder that failed before
		// the destination existed. Treat that encode as affected so the shared
		// worker is replaced for all of its users.
		for (saved, _) in store.entries().filter(|(saved, _)| saved.on) {
			let encode = saved.encode.at(canvas.framerate_value());
			if !before.contains_key(&saved.id) && self.video.get(&encode).is_some_and(|video| video.error.is_some()) {
				retry_failed_encodes.insert(encode);
			}
		}
		// Evict every user of a failed video together. They all need to name
		// the replacement track, even if only one destination was edited.
		before.retain(|id, push| {
			let retry_push = retry.all || retry.ids.contains(id.as_str());
			if retry_failed_encodes.contains(&push.encode) || (retry_push && push.destination.state().is_final()) {
				if let Some(mut video) = self.video.leave(&push.encode) {
					video.retire_output(&mut self.retiring);
				}
				return false;
			}
			true
		});
		let new_aac = store.entries().any(|(saved, _)| {
			saved.on
				&& saved.audio == AudioCodec::Aac
				&& !before.contains_key(&saved.id)
				&& !retry.blocked.contains(saved.id.as_str())
		});
		let retry_aac = self.aac.error().is_some()
			&& (retry.all
				|| new_aac || store
				.settings()
				.any(|saved| saved.on && saved.audio == AudioCodec::Aac && retry.ids.contains(saved.id.as_str())));
		let needs_aac = store.settings().any(|saved| saved.on && saved.audio == AudioCodec::Aac);
		if !needs_aac {
			if !self.aac.is_empty() {
				let _ = self.aac.finish();
			}
		} else if self.aac.is_empty() || retry_aac {
			self.aac
				.set(open_aac(self.route.broadcast(), self.catalog.clone(), input).map_err(|error| error.to_string()));
		}
		for (saved, endpoint) in store.entries().filter(|(saved, _)| saved.on) {
			if retry.blocked.contains(saved.id.as_str()) && !(retry.all || retry.ids.contains(saved.id.as_str())) {
				continue;
			}
			let encode = saved.encode.at(canvas.framerate_value());
			if !(retry_aac && saved.audio == AudioCodec::Aac)
				&& before
					.get(&saved.id)
					.is_some_and(|push| push.endpoint == endpoint && push.encode == encode && push.audio == saved.audio)
			{
				self.pushes.insert(saved.id.clone(), before.remove(&saved.id).unwrap());
				continue;
			}
			let track = match self.video.join(&encode) {
				Some(video) => video.track.clone(),
				None => {
					let video = Video::start(
						&mut self.openers,
						gpu.clone(),
						scalers.clone(),
						canvas,
						encode,
						self.route.broadcast().clone(),
						self.catalog.clone(),
					);
					let track = video.track.clone();
					self.video.open(encode, video);
					track
				}
			};
			let audio = match saved.audio {
				AudioCodec::Opus => "audio",
				AudioCodec::Aac => "aac",
			};
			let renditions = select::Broadcast::default()
				.video(select::Video::default().name(&track))
				.audio(select::Audio::default().name(audio));
			let destination = self.egress.add(
				Target::new(endpoint.clone())
					.with_renditions(renditions)
					.expect("studio always selects video and audio renditions"),
			);
			self.pushes.insert(
				saved.id.clone(),
				Push {
					endpoint,
					encode,
					audio: saved.audio,
					destination,
				},
			);
		}
		for push in before.into_values() {
			drop(push.destination);
			if let Some(mut video) = self.video.leave(&push.encode) {
				video.retire_output(&mut self.retiring);
			}
		}
	}

	fn status(&self, saved: &Saved) -> (&'static str, Option<String>) {
		let Some(push) = self.pushes.get(&saved.id) else {
			return ("off", None);
		};
		self.status_for_push(push)
	}
}

fn open_aac(
	broadcast: &moq_net::broadcast::Producer,
	catalog: moq_mux::catalog::Producer,
	input: moq_audio::encode::Input,
) -> anyhow::Result<moq_audio::encode::Producer> {
	use moq_audio::encode::{Backend, Codec, Config, Producer};
	let mut options = program_audio_options(&input);
	options.track = Some("aac".into());
	options.config = Config::from_input(Codec::Aac, &input);
	options.config.backend = Backend::Auto;
	options.config.bitrate = Some(AUDIO_BITRATE);
	Ok(Producer::new(broadcast, catalog, input, &options)?)
}

impl Video {
	/// Closing an encoder waits for its queued frames. Wait off the actor, so
	/// the other outputs keep their frames.
	fn retire_output(&mut self, retiring: &mut tokio::task::JoinSet<()>) {
		if let Some(output) = self.output.take() {
			retiring.spawn_blocking(move || drop(output));
		}
	}

	fn start(
		openers: &mut tokio::task::JoinSet<()>,
		gpu: Gpu,
		scalers: export::Scalers,
		canvas: moq_scene::Canvas,
		encode: Encode,
		broadcast: moq_net::broadcast::Producer,
		catalog: moq_mux::catalog::Producer,
	) -> Self {
		let track = format!("video-{:016x}", rand::random::<u64>());
		let name = track.clone();
		let (sender, receiver) = oneshot::channel();
		// Backend probing and opening a hardware session must not interrupt the
		// mixer's render clock or an already live destination.
		let runtime = tokio::runtime::Handle::current();
		openers.spawn_blocking(move || {
			let result = runtime.block_on(async {
				let size = encode.size(canvas);
				anyhow::ensure!(
					size.width.max(size.height) <= gpu.device.limits().max_texture_dimension_2d,
					"destination size exceeds the GPU texture limit"
				);
				let rate = moq_video::FrameRate::new(encode.framerate, 1)?;
				let mut config = crate::ladder::encoder_config(size, rate);
				config.codec = encode.codec.into();
				config.bitrate = Some(encode.rate());
				config.join = encode.keyframe;
				if encode.constant {
					config.qp = moq_video::encode::Qp::default().with_min(0);
				}
				if encode.codec == Codec::Av1 {
					config.resize = Some(Default::default());
				}
				let (exporter, config, _) =
					moq_video::render::export::Exporter::new(&gpu.device, &gpu.queue, &config).await?;
				let mut options = moq_video::encode::Options::new(config);
				options.track = Some(name);
				let producer = moq_video::encode::Producer::new(&broadcast, catalog, options).await?;
				let scaler = scalers.get(&gpu, canvas.size(), size);
				let rung = VideoRung {
					exporter,
					producer,
					scaler,
					gate: None,
				};
				VideoOutput::spawn(vec![rung])
			});
			let _ = sender.send(result);
		});
		Self {
			track,
			opening: Some(receiver),
			output: None,
			error: None,
			phase: canvas.framerate_value() - encode.framerate,
		}
	}

	fn frame(&mut self, tick: &mut export::Tick, fps: u32, canvas_fps: u32) {
		if let Some(receiver) = &mut self.opening {
			match receiver.try_recv() {
				Err(oneshot::error::TryRecvError::Empty) => return,
				Err(_) => self.error = Some("video encoder worker stopped".into()),
				Ok(Err(error)) => self.error = Some(format!("video encoder: {error:#}")),
				Ok(Ok(output)) => self.output = Some(output),
			}
			self.opening = None;
		}
		let Some(output) = &mut self.output else { return };
		if let Some(error) = output.failure() {
			self.error = Some(error);
			return;
		}
		self.phase += fps;
		if self.phase >= canvas_fps {
			self.phase -= canvas_fps;
			output.send(tick, false);
		}
	}
}

#[cfg(test)]
mod test;
